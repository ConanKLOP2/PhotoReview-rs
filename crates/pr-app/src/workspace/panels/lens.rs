//! Rust-only (no C# counterpart): the "Lens corrections" panel of Develop: one value text and one mouse slider per
//! value of the lens correction. The sliders act as those of [`super::develop`]. Above them a switch for the lens
//! profile inside the file, for a photo developed from sensor data whose file has one, and a switch for the lens
//! database with a line that says which lens it found, or why none. While the panel is on screen the open photo is
//! looked up, also with that switch off.

use pr_core::text::ignore_case_key;

use crate::coordinators::lens_lookup::{LensFound, LensRefusal};
use crate::coordinators::zoom_detail::catch_job;
use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, LensDatabaseInfo, LensProfileInfo, MainViewModel, Revisions, WorkspaceEvent};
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
const DATABASE_CODE: u32 = 162;
const DATABASE_LINE_CODE: u32 = 163;
const DATABASE_NOTE_CODE: u32 = 164;
/// The ids of the further rows of a text that is wrapped.
const PROFILE_REASON_MORE: [u32; 2] = [165, 166];
const DATABASE_LINE_MORE: [u32; 2] = [167, 168];
const DATABASE_NOTE_MORE: [u32; 2] = [169, 170];

/// Thread name of the lookup job of this panel.
const LOOKUP_THREAD: &str = "PhotoReviewRs.LensLookup";

/// The switch of the lens database, in the UI language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseSwitch {
    pub text: String,
    pub on: bool,
    /// It can always be switched off, and on only when the database has a profile for the photo.
    pub enabled: bool,
    /// The lens that is used, or why none.
    pub line: String,
    /// That the camera may have corrected the picture already.
    pub note: Option<String>,
}

/// The photo was looked up.
#[derive(Debug)]
pub struct Event {
    /// False when the lookup broke off or could not read the photo: it is not asked again while that photo stays on
    /// the panel.
    answered: bool,
}

/// What the view model keeps for the panel.
#[derive(Debug, Default)]
pub struct State {
    /// The photo a lookup was started for.
    asked: Option<String>,
}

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
    /// `None`: no lens database.
    pub database: Option<DatabaseSwitch>,
    /// A slider of the panel is away from where it changes nothing.
    pub resettable: bool,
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
        chosen: vm.chosen_param(),
        target: Some(target),
        profile: vm
            .lens_profile_info()
            .map(|info| vm.with_ctx(|ctx| profile_switch(ctx.texts.code(), info))),
        database: vm
            .lens_database_info()
            .map(|info| vm.with_ctx(|ctx| database_switch(ctx.texts.code(), &info))),
        resettable: edit_rows::cleared_section(recipe.clone(), PanelKind::Lens) != recipe,
    }
}

fn database_switch(language: &str, info: &LensDatabaseInfo) -> DatabaseSwitch {
    let text = |text: FeatureText<'_>| feature_texts::text_for(language, text);
    let matched = matches!(info.found, Some(LensFound::Found { .. }));
    let overruled = info.on && info.file_profile;
    let line = match &info.found {
        _ if overruled => text(FeatureText::LensDatabaseFileProfile),
        None => text(FeatureText::LensDatabaseLooking),
        Some(LensFound::Found { name, .. }) => text(FeatureText::LensDatabaseName { name }),
        Some(LensFound::Refused(reason)) => text(FeatureText::LensDatabaseRefused(*reason)),
    };
    DatabaseSwitch {
        text: text(FeatureText::LensDatabaseSwitch),
        on: info.on,
        enabled: info.on || matched,
        line,
        note: (matched && !overruled && !info.sensor).then(|| text(FeatureText::LensDatabaseCameraCorrected)),
    }
}

/// Looks the open photo up while the panel is on screen.
pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    let open = vm.edit_photo().filter(|_| visible).map(str::to_owned);
    let state = &mut vm.panel_states_mut().lens;
    // Another photo, or the panel closed: coming back asks again for one that could not be read.
    if state.asked != open {
        state.asked = None;
    }
    let Some((lens, photo)) = visible.then(|| vm.lens_lookup_wanted()).flatten() else {
        return ChangeSet::default();
    };
    let state = &mut vm.panel_states_mut().lens;
    if state.asked.as_deref() == Some(photo.as_str()) {
        return ChangeSet::default();
    }
    state.asked = Some(photo.clone());
    let send = vm.panel_sender();
    vm.panel_runner().run(
        LOOKUP_THREAD,
        Box::new(move || {
            let answered = catch_job(
                || lens.find(&photo, &ignore_case_key(&photo)) != LensFound::Refused(LensRefusal::Unreadable),
                |_| false,
            );
            send(WorkspaceEvent::Lens(Event { answered }));
        }),
    );
    ChangeSet::default()
}

pub fn handle_event(vm: &mut MainViewModel, event: &Event) -> ChangeSet {
    if event.answered {
        // The answer may be dropped again (the file changed): then it is asked anew.
        vm.panel_states_mut().lens.asked = None;
        vm.redo_missed_lens();
    }
    vm.note_panel_data(PanelKind::Lens)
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
            wrapped(out, target, PROFILE_REASON_CODE, PROFILE_REASON_MORE, reason);
        }
    }
    if let Some(database) = &snapshot.database {
        let area = out.row(ROW);
        out.push(
            target.index(DATABASE_CODE),
            area,
            ItemKind::Check {
                text: database.text.clone(),
                checked: database.on,
            },
            database.enabled,
        );
        out.tooltip(target.index(DATABASE_CODE), database.line.clone());
        wrapped(out, target, DATABASE_LINE_CODE, DATABASE_LINE_MORE, &database.line);
        if let Some(note) = &database.note {
            wrapped(out, target, DATABASE_NOTE_CODE, DATABASE_NOTE_MORE, note);
        }
    }
    let values = edit_rows::params_of(PanelKind::Lens)
        .zip(&snapshot.rows)
        .zip(&snapshot.sliders);
    for ((param, row), &slider) in values {
        edit_rows::push(out, target, param, row, slider, snapshot.chosen == Some(param));
    }
    develop::reset_button(out, target, snapshot.resettable);
}

fn wrapped(out: &mut PanelBuilder<'_>, target: &Target, code: u32, more: [u32; 2], text: &str) {
    let [second, third] = more;
    out.wrapped_label([code, second, third].map(|code| target.index(code)), text);
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (target, code) = develop::hit(outcome, snapshot.target.as_ref())?;
    let command = if code == PROFILE_CODE && matches!(outcome, Outcome::Click { .. }) {
        develop::Command::LensProfile
    } else if code == DATABASE_CODE && matches!(outcome, Outcome::Click { .. }) {
        develop::Command::LensDatabase
    } else {
        develop::reset_command(code, *outcome, PanelKind::Lens)
            .or_else(|| develop::row_command(code, *outcome, item))?
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    develop::apply(vm, action)
}
