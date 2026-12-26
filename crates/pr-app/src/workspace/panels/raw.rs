//! Rust-only (no C# counterpart): the RAW panel of Develop: the switch "develop from sensor data" and its four sensor
//! values. Shown for a RAW in edit mode, and as a hint for the other half of a RAW pair. Without a decoder of sensor
//! data connected the panel adds nothing.

use crate::coordinators::raw_sensor::{NOISE_BASE_LOST, RawState};
use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::viewmodels::edit::RawField;
use crate::viewmodels::main::{ChangeSet, MainViewModel, RawPanelInfo, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::edit_rows;
use crate::workspace::scene::ItemKind;

/// The item ids, above the codes of the rows and buttons of the other Develop panels.
const SWITCH_CODE: u32 = 140;
const HINT_CODE: u32 = 141;
const STATE_CODE: u32 = 142;
/// The sliders and their texts, plus the place of the value in [`RawField::ALL`].
const SLIDER_CODE: u32 = 144;
const LABEL_CODE: u32 = 150;

/// Heights of one value's row, as those of the other sliders.
const LABEL_HEIGHT: f64 = 18.0;
const SLIDER_HEIGHT: f64 = 14.0;

/// The texts of the panel, in the UI language.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None`: the panel shows nothing.
    pub content: Option<Content>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// Only the sentence that says to show the RAW of the pair.
    PairHint { target: Target, text: String },
    Switch {
        target: Target,
        text: String,
        on: bool,
        /// Off and unusable: the switch takes no click.
        enabled: bool,
        /// The reason when unusable, else what the switch costs.
        tip: String,
        /// The reason when unusable.
        reason: Option<String>,
        /// What happens to the photo on screen.
        state: Option<String>,
        /// One per value of [`RawField::ALL`] while on: its text and value.
        rows: Vec<(String, i32)>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Toggle,
    /// A click on a slider.
    Set(RawField, i32),
    /// The slider is dragged to the value.
    Drag(RawField, i32),
    /// The drag ended at the value; `None` when there is no release position.
    DragEnd(Option<(RawField, i32)>),
    /// A double click on a slider.
    Clear(RawField),
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let (Some(info), Some((_, target))) = (vm.raw_panel_info(), develop::open_recipe(vm)) else {
        return Snapshot::default();
    };
    Snapshot {
        content: Some(vm.with_ctx(|ctx| content(ctx.texts.code(), info, target))),
    }
}

/// The line for a photo that was not developed. The reason of a lost noise reduction picture is in the UI language.
pub(crate) fn raw_failed_text(language: &str, reason: &str) -> String {
    let lost;
    let reason = if reason == NOISE_BASE_LOST {
        lost = feature_texts::text_for(language, FeatureText::RawNoiseLost);
        lost.as_str()
    } else {
        reason
    };
    feature_texts::text_for(language, FeatureText::RawFailed { reason })
}

fn content(language: &str, info: RawPanelInfo, target: Target) -> Content {
    let text = |text: FeatureText<'_>| feature_texts::text_for(language, text);
    if info.pair_hint {
        return Content::PairHint {
            target,
            text: text(FeatureText::RawPairHint),
        };
    }
    let on = info.raw.is_on();
    let reason = info
        .unavailable
        .as_deref()
        .map(|reason| text(FeatureText::RawUnavailable { reason }));
    let state = info.state.as_ref().map(|state| match state {
        RawState::Developing => text(FeatureText::RawDeveloping),
        RawState::Reduced => text(FeatureText::RawReduced),
        RawState::Failed(reason) => raw_failed_text(language, reason),
    });
    let rows = if on {
        RawField::ALL
            .into_iter()
            .map(|field| {
                let value = field.value(&info.raw);
                (text(FeatureText::RawRow { field, value }), value)
            })
            .collect()
    } else {
        Vec::new()
    };
    Content::Switch {
        target,
        text: text(FeatureText::RawSwitch),
        on,
        enabled: on || reason.is_none(),
        tip: reason.clone().unwrap_or_else(|| text(FeatureText::RawCost)),
        reason,
        state,
        rows,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    // The same word in both languages.
    out.section("RAW".to_owned());
    match &snapshot.content {
        None => {}
        Some(Content::PairHint { target, text }) => {
            out.label(target.index(HINT_CODE), text.clone());
            out.tooltip(target.index(HINT_CODE), text.clone());
        }
        Some(Content::Switch {
            target,
            text,
            on,
            enabled,
            tip,
            reason,
            state,
            rows,
        }) => {
            let area = out.row(ROW);
            out.push(
                target.index(SWITCH_CODE),
                area,
                ItemKind::Check {
                    text: text.clone(),
                    checked: *on,
                },
                *enabled,
            );
            out.tooltip(target.index(SWITCH_CODE), tip.clone());
            for (code, line) in [(HINT_CODE, reason), (STATE_CODE, state)] {
                if let Some(line) = line {
                    out.label(target.index(code), line.clone());
                    out.tooltip(target.index(code), line.clone());
                }
            }
            for ((at, field), (row, value)) in (0_u32..).zip(RawField::ALL).zip(rows) {
                let area = out.row(LABEL_HEIGHT + SLIDER_HEIGHT);
                out.push(
                    target.index(LABEL_CODE + at),
                    RectD {
                        height: LABEL_HEIGHT,
                        ..area
                    },
                    ItemKind::Label { text: row.clone() },
                    true,
                );
                let (min, max) = field.range();
                out.push(
                    target.index(SLIDER_CODE + at),
                    RectD {
                        y: area.y + LABEL_HEIGHT,
                        height: SLIDER_HEIGHT,
                        ..area
                    },
                    ItemKind::Slider {
                        value: f64::from(*value),
                        min: f64::from(min),
                        max: f64::from(max),
                    },
                    true,
                );
            }
        }
    }
}

/// The value of the slider with `code`.
fn field_of(code: u32) -> Option<RawField> {
    let at = usize::try_from(code.checked_sub(SLIDER_CODE)?).ok()?;
    RawField::ALL.get(at).copied()
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let id = match *outcome {
        Outcome::Click { id, .. } | Outcome::Drag { id, .. } | Outcome::DragEnd { id, .. } => id,
        Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
        _ => return None,
    };
    let Some(Content::Switch { target, .. }) = &snapshot.content else {
        return None;
    };
    let code = target.code(id.index)?;
    let command = match (field_of(code), *outcome) {
        (None, Outcome::Click { .. }) if code == SWITCH_CODE => Command::Toggle,
        (Some(field), Outcome::Click { at, .. }) => Command::Set(field, edit_rows::value_at(item?, at, field.range())?),
        (Some(field), Outcome::Drag { at, .. }) => Command::Drag(field, edit_rows::value_at(item?, at, field.range())?),
        // Without the item the drag still ends.
        (Some(field), Outcome::DragEnd { at, .. }) => Command::DragEnd(
            item.and_then(|item| edit_rows::value_at(item, at, field.range()))
                .map(|value| (field, value)),
        ),
        (Some(_), Outcome::DragCancel(_)) => Command::DragEnd(None),
        (Some(field), Outcome::DoubleClick(_)) => Command::Clear(field),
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
        Command::Toggle => vm.raw_toggle(photo, epoch),
        Command::Set(field, value) => vm.raw_set(photo, epoch, field, value),
        Command::Drag(field, value) => vm.raw_drag(photo, epoch, field, value),
        Command::DragEnd(last) => {
            let mut changes = last
                .map(|(field, value)| vm.raw_drag(photo, epoch, field, value))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::Clear(field) => vm.raw_set(photo, epoch, field, 0),
    }
}
