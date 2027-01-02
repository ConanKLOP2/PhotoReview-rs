//! Rust-only (no C# counterpart): the RAW panel of Develop: the switch "develop from sensor data" and its four sensor
//! values. Shown for a RAW in edit mode, and as a hint for the other half of a RAW pair. Without a decoder of sensor
//! data connected the panel adds nothing. With the AI tools connected it also holds "Reduce noise with AI", which a
//! photo that is no RAW shows unusable, with the reason. While on it also chooses the camera profile (experimental).

use crate::coordinators::raw_sensor::{NOISE_BASE_LOST, RawState};
use crate::input::primitives::RectD;
use crate::localization::ai_texts::{self, AiText};
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::proof_texts;
use crate::viewmodels::edit::{RawField, TypedValue};
use crate::viewmodels::main::{AiNoiseView, ChangeSet, DEFAULT_NOISE_STRENGTH, MainViewModel, RawPanelInfo, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::ai_status::{self, AI_CANCEL_CODE, DOWNLOAD_CODE, INSTALL_CODE};
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::edit_rows::{self, CODE_BITS};
use crate::workspace::panels::masks;
use crate::workspace::scene::ItemKind;

/// The item ids, above the codes of the rows and buttons of the other Develop panels.
const SWITCH_CODE: u32 = 140;
const HINT_CODE: u32 = 141;
/// The bar above the line that says the photo is being developed.
const STATE_BAR_CODE: u32 = 142;
/// The sliders and their texts, plus the place of the value in [`RawField::ALL`].
const SLIDER_CODE: u32 = 144;
const LABEL_CODE: u32 = 150;

/// Noise reduction. Its question, progress and note use the codes of [`ai_status::build_ai_status`].
const NOISE_RUN_CODE: u32 = 160;
const NOISE_STRENGTH_CODE: u32 = 161;
const NOISE_LABEL_CODE: u32 = 162;
const NOISE_REMAKE_CODE: u32 = 163;
const NOISE_REMOVE_CODE: u32 = 164;
/// Three rows each.
const NOISE_WARNING_CODE: u32 = 165;
const NOISE_TIME_CODE: u32 = 171;
const NOISE_REASON_CODE: u32 = 177;
/// Three rows each: why the switch is unusable, above the sliders; what happens to the photo on screen, at the end.
const UNAVAILABLE_CODE: u32 = 236;
const STATE_CODE: u32 = 239;
/// Camera profile: the two buttons, then three rows each for the name, the copyright and the note.
const PROFILE_CHOOSE_CODE: u32 = 242;
const PROFILE_NONE_CODE: u32 = 243;
const PROFILE_NAME_CODE: u32 = 244;
const PROFILE_COPYRIGHT_CODE: u32 = 247;
const PROFILE_NOTE_CODE: u32 = 250;
const _: () = assert!(
    UNAVAILABLE_CODE >= ai_status::OFFER_END
        && UNAVAILABLE_CODE + 3 <= STATE_CODE
        && STATE_CODE + 3 <= PROFILE_CHOOSE_CODE
        && PROFILE_NOTE_CODE + 3 <= 1 << CODE_BITS
);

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
        /// `state` says the photo is being developed.
        developing: bool,
        /// One per value of [`RawField::ALL`] while on: its text and value.
        rows: Vec<(String, i32)>,
        /// `None` without the AI tools.
        noise: Option<Box<AiNoiseView>>,
        /// `None` while off.
        profile: Option<Box<CameraProfileRows>>,
    },
    /// A photo that is no RAW: noise reduction is shown unusable.
    NotRaw { target: Target },
}

/// The part of the camera profile.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraProfileRows {
    pub choose: String,
    /// The button that takes the profile off; `None` without one.
    pub none: Option<String>,
    /// Name and copyright of the profile.
    pub name: Option<String>,
    pub copyright: Option<String>,
    /// Why it cannot be on with AI noise reduction, while one of the two is on.
    pub note: Option<String>,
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
    /// A double click on the value text: asks for the value.
    Type(RawField),
    /// "Reduce noise with AI" and "Make again".
    Noise,
    NoiseRemove,
    /// A click on the strength slider, or its double click.
    NoiseSet(i32),
    NoiseDrag(i32),
    /// The drag of the strength ended at the value; `None` when there is no release position.
    NoiseDragEnd(Option<i32>),
    AiDownload,
    AiInstall,
    AiCancel,
    ProfileChoose,
    ProfileNone,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((_, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let Some(info) = vm.raw_panel_info() else {
        let not_raw = vm.ai_noise_refused();
        return Snapshot {
            content: not_raw.then_some(Content::NotRaw { target }),
        };
    };
    let noise = vm.ai_noise_view().map(Box::new);
    let noise_on = vm.edit_recipe().is_some_and(|recipe| recipe.ai_noise.is_some());
    Snapshot {
        content: Some(vm.with_ctx(|ctx| content(ctx.texts.code(), info, target, noise, noise_on))),
    }
}

/// The line for a photo that was not developed. The reason of a lost noise reduction picture is in the UI language;
/// with `remake` the line says instead what to do about it.
pub(crate) fn raw_failed_text(language: &str, reason: &str, remake: bool) -> String {
    let camera = proof_texts::camera_reason(language, reason);
    let reason = camera.as_deref().unwrap_or(reason);
    let lost;
    let reason = if reason == NOISE_BASE_LOST {
        if remake {
            return feature_texts::text_for(language, FeatureText::RawNoiseRemake);
        }
        lost = feature_texts::text_for(language, FeatureText::RawNoiseLost);
        lost.as_str()
    } else {
        reason
    };
    feature_texts::text_for(language, FeatureText::RawFailed { reason })
}

fn content(
    language: &str,
    info: RawPanelInfo,
    target: Target,
    noise: Option<Box<AiNoiseView>>,
    noise_on: bool,
) -> Content {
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
        RawState::Failed(reason) => raw_failed_text(language, reason, true),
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
    let chosen = info.raw.camera_profile.is_some();
    let rows_of_profile = || CameraProfileRows {
        choose: proof_texts::camera_choose(language),
        none: chosen.then(|| proof_texts::camera_none(language)),
        name: info.camera_profile.as_ref().map_or_else(
            || chosen.then(|| proof_texts::camera_chosen(language)),
            |(name, _)| Some(proof_texts::camera_name(language, name)),
        ),
        copyright: info
            .camera_profile
            .as_ref()
            .filter(|(_, copyright)| !copyright.is_empty())
            .map(|(_, copyright)| proof_texts::camera_copyright(language, copyright)),
        note: (chosen || noise_on).then(|| proof_texts::camera_noise_note(language)),
    };
    let profile = on.then(|| Box::new(rows_of_profile()));
    Content::Switch {
        target,
        text: text(FeatureText::RawSwitch),
        on,
        enabled: on || reason.is_none(),
        tip: reason.clone().unwrap_or_else(|| text(FeatureText::RawCost)),
        reason,
        state,
        developing: matches!(info.state, Some(RawState::Developing)),
        rows,
        noise,
        profile,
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
            developing,
            rows,
            noise,
            profile,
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
            if let Some(reason) = reason {
                ai_status::wrapped(out, target, UNAVAILABLE_CODE, reason);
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
                out.entry(target.index(LABEL_CODE + at));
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
            if let Some(profile) = profile {
                build_profile(profile, target, reason.is_none(), out);
            }
            if let Some(noise) = noise {
                build_noise(noise, target, reason.is_none(), out);
            }
            // It comes and goes on its own, and no slider of this panel or of those below may move under the mouse: it
            // ends the panel, and its room is kept while the switch is on.
            let rebuild = noise
                .as_ref()
                .and_then(|noise| noise.status.progress.as_ref())
                .filter(|progress| !progress.cancel);
            if !rows.is_empty() || state.is_some() || rebuild.is_some() {
                let ids = [STATE_CODE, STATE_CODE + 1, STATE_CODE + 2].map(|code| target.index(code));
                let bar = target.index(STATE_BAR_CODE);
                match (rebuild, state.as_deref()) {
                    // In place of the state line, which would say the same.
                    (Some(progress), _) => out.reserved_progress(bar, ids, &progress.text),
                    (None, Some(state)) if *developing => out.reserved_progress(bar, ids, state),
                    (None, state) => out.reserved_label(ids, state),
                }
            }
        }
        Some(Content::NotRaw { target }) => {
            let area = out.row(ROW);
            let text = ai_texts::text_for(out.language(), AiText::NoiseReduce);
            out.push(target.index(NOISE_RUN_CODE), area, ItemKind::Primary { text }, false);
            let reason = ai_texts::text_for(out.language(), AiText::NoiseOnlyRaw);
            ai_status::wrapped(out, target, NOISE_REASON_CODE, &reason);
        }
    }
}

fn build_profile(profile: &CameraProfileRows, target: &Target, usable: bool, out: &mut PanelBuilder<'_>) {
    profile_button(out, target.index(PROFILE_CHOOSE_CODE), &profile.choose, usable);
    if let Some(name) = &profile.name {
        ai_status::wrapped(out, target, PROFILE_NAME_CODE, name);
    }
    if let Some(copyright) = &profile.copyright {
        ai_status::wrapped(out, target, PROFILE_COPYRIGHT_CODE, copyright);
    }
    if let Some(none) = &profile.none {
        profile_button(out, target.index(PROFILE_NONE_CODE), none, true);
    }
    if let Some(note) = &profile.note {
        ai_status::wrapped(out, target, PROFILE_NOTE_CODE, note);
    }
}

fn profile_button(out: &mut PanelBuilder<'_>, id: u32, text: &str, enabled: bool) {
    let area = out.row(ROW);
    let item = ItemKind::Button {
        text: text.to_owned(),
        active: false,
    };
    out.push(id, area, item, enabled);
}

fn build_noise(noise: &AiNoiseView, target: &Target, usable: bool, out: &mut PanelBuilder<'_>) {
    let text = |out: &PanelBuilder<'_>, text| ai_texts::text_for(out.language(), text);
    if let Some(strength) = noise.strength {
        let label = ai_texts::noise_strength(out.language(), strength);
        let ids = (target.index(NOISE_LABEL_CODE), target.index(NOISE_STRENGTH_CODE));
        masks::slider(out, ids, &label, i32::from(strength), (0, 100));
    }
    // Nothing runs, and the picture is not being rebuilt: a run would be refused.
    let idle = noise.status.offer.is_none() && noise.status.progress.is_none();
    // What a run means, on the button that starts one.
    let mut about = vec![text(out, AiText::NoiseStrongOnly)];
    if idle && usable {
        if noise.turns_on_sensor {
            about.push(text(out, AiText::NoiseSensorToo));
        }
        about.extend(noise.estimate.iter().skip(1).cloned());
    }
    if noise.strength.is_some() {
        if usable {
            // Unusable while a job or a rebuild runs, not gone: "take off" must not move under the mouse.
            let area = out.row(ROW);
            let label = text(out, AiText::MakeAgain);
            let button = ItemKind::Button {
                text: label,
                active: false,
            };
            out.push(target.index(NOISE_REMAKE_CODE), area, button, idle);
            // No row says how long it takes here.
            about.extend(noise.estimate.first().filter(|_| idle).cloned());
            out.tooltip(target.index(NOISE_REMAKE_CODE), about.join(". "));
        }
        ai_status::wide_button(out, target.index(NOISE_REMOVE_CODE), AiText::NoiseTakeOff);
    } else if idle {
        ai_status::primary_button(out, target.index(NOISE_RUN_CODE), AiText::NoiseReduce, usable);
        out.tooltip(target.index(NOISE_RUN_CODE), about.join(". "));
        // How long it takes.
        if let Some(time) = noise.estimate.first().filter(|_| usable) {
            ai_status::wrapped(out, target, NOISE_TIME_CODE, time);
        }
    } else if noise.status.offer.is_some() {
        // The button and its tooltip are gone, and the question does not warn.
        let warning = text(out, AiText::NoiseStrongOnly);
        ai_status::wrapped(out, target, NOISE_WARNING_CODE, &warning);
    }
    ai_status::build_ai_status(&noise.status, target, out);
}

/// The value of the slider with `code`.
fn field_of(code: u32) -> Option<RawField> {
    let at = usize::try_from(code.checked_sub(SLIDER_CODE)?).ok()?;
    RawField::ALL.get(at).copied()
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Some(Content::Switch { target, .. }) = &snapshot.content else {
        return None;
    };
    let (target, code) = develop::hit(outcome, Some(target))?;
    if let Some(command) = noise_command(code, outcome, item) {
        return Some(Action {
            target: target.clone(),
            command,
        });
    }
    let command = match (field_of(code), *outcome) {
        (None, Outcome::Click { .. }) if code == SWITCH_CODE => Command::Toggle,
        (None, Outcome::Click { .. }) if code == PROFILE_CHOOSE_CODE => Command::ProfileChoose,
        (None, Outcome::Click { .. }) if code == PROFILE_NONE_CODE => Command::ProfileNone,
        (Some(field), Outcome::Click { at, .. }) => Command::Set(field, edit_rows::value_at(item?, at, field.range())?),
        (Some(field), Outcome::Drag { at, .. }) => Command::Drag(field, edit_rows::value_at(item?, at, field.range())?),
        // Without the item the drag still ends.
        (Some(field), Outcome::DragEnd { at, .. }) => Command::DragEnd(
            item.and_then(|item| edit_rows::value_at(item, at, field.range()))
                .map(|value| (field, value)),
        ),
        (Some(_), Outcome::DragCancel(_)) => Command::DragEnd(None),
        (Some(field), Outcome::DoubleClick(_)) => Command::Clear(field),
        (None, Outcome::DoubleClick(_)) => Command::Type(label_field_of(code)?),
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

/// The value whose text has `code`.
fn label_field_of(code: u32) -> Option<RawField> {
    let at = usize::try_from(code.checked_sub(LABEL_CODE)?).ok()?;
    RawField::ALL.get(at).copied()
}

/// What `outcome` on the part of the noise reduction with `code` asks for.
fn noise_command(code: u32, outcome: &Outcome, item: Option<RectD>) -> Option<Command> {
    if code == NOISE_STRENGTH_CODE {
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, (0, 100)));
        return match *outcome {
            Outcome::Click { at: position, .. } => at(position).map(Command::NoiseSet),
            Outcome::Drag { at: position, .. } => at(position).map(Command::NoiseDrag),
            // Without the item the drag still ends.
            Outcome::DragEnd { at: position, .. } => Some(Command::NoiseDragEnd(at(position))),
            Outcome::DragCancel(_) => Some(Command::NoiseDragEnd(None)),
            Outcome::DoubleClick(_) => Some(Command::NoiseSet(i32::from(DEFAULT_NOISE_STRENGTH))),
            _ => None,
        };
    }
    if !matches!(outcome, Outcome::Click { .. }) {
        return None;
    }
    match code {
        NOISE_RUN_CODE | NOISE_REMAKE_CODE => Some(Command::Noise),
        NOISE_REMOVE_CODE => Some(Command::NoiseRemove),
        DOWNLOAD_CODE => Some(Command::AiDownload),
        INSTALL_CODE => Some(Command::AiInstall),
        AI_CANCEL_CODE => Some(Command::AiCancel),
        _ => None,
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    let Some((photo, epoch)) = action.target.live(vm) else {
        return ChangeSet::default();
    };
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
        Command::Type(field) => vm.edit_type(photo, epoch, TypedValue::Raw(field)),
        Command::Noise => vm.reduce_noise_without_profile(photo, epoch),
        Command::ProfileChoose => vm.camera_profile_choose(photo, epoch),
        Command::ProfileNone => vm.camera_profile_clear(photo, epoch),
        Command::NoiseRemove => vm.noise_remove(photo, epoch),
        Command::NoiseSet(value) => vm.noise_set(photo, epoch, value),
        Command::NoiseDrag(value) => vm.noise_drag(photo, epoch, value),
        Command::NoiseDragEnd(last) => {
            let mut changes = last.map(|value| vm.noise_drag(photo, epoch, value)).unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::AiDownload => vm.ai_download(),
        Command::AiInstall => vm.ai_install_from_file(),
        Command::AiCancel => vm.cancel_ai(),
    }
}
