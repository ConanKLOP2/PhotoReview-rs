//! Rust-only (no C# counterpart): the Perspective panel of Develop: the sliders that correct a tilted camera
//! ([`super::look_rows`]). Their values are those of the photo as the screen shows it. Below them is the guided upright
//! tool, which finds them from lines drawn on the photo ([`super::upright_guides`]), and the three buttons of the
//! automatic upright, which finds them from the straight edges of the photo.

use pr_imaging::develop::auto_upright::AutoUprightMode;

use crate::input::primitives::RectD;
use crate::localization::look_texts::{self, LookText};
use crate::localization::upright_texts::{self, UprightText};
use crate::viewmodels::edit::{AutoKind, LookField};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::look_rows::{self, LookRow};
use crate::workspace::scene::ItemKind;

const FIELDS: [LookField; 6] = [
    LookField::PerspVertical,
    LookField::PerspHorizontal,
    LookField::PerspAspect,
    LookField::PerspScale,
    LookField::PerspOffsetX,
    LookField::PerspOffsetY,
];

/// The item codes of the guided upright tool, below those of the sliders.
const GUIDE_CODE: u32 = 1;
const DONE_CODE: u32 = 2;
const CLEAR_CODE: u32 = 3;
const LINE_CODE: u32 = 4;
/// The automatic upright: the buttons have these codes in the order of [`MODES`].
const AUTO_CODE: u32 = 5;
const MODES: [AutoUprightMode; 3] = [AutoUprightMode::Level, AutoUprightMode::Vertical, AutoUprightMode::Full];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub target: Option<Target>,
    /// Empty without an open recipe.
    pub rows: Vec<LookRow>,
    /// The line of the guided upright tool while it is open.
    pub guiding: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Slider(look_rows::Command),
    /// Opens the guided upright tool, or closes it without a change.
    Guided,
    Done,
    ClearLines,
    Auto(AutoUprightMode),
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    Snapshot {
        target: Some(target),
        rows: look_rows::rows(vm, &recipe, &FIELDS),
        guiding: vm.is_guiding().then(|| vm.guide_status()),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(look_texts::text_for(out.language(), LookText::PanelPerspective));
    let Some(target) = &snapshot.target else {
        return;
    };
    for row in &snapshot.rows {
        look_rows::push(out, target, row);
    }
    if snapshot.rows.is_empty() {
        return;
    }
    let button = |out: &mut PanelBuilder<'_>, code: u32, rect: RectD, text: UprightText, active: bool| {
        let text = upright_texts::text_for(out.language(), text);
        out.push(target.index(code), rect, ItemKind::Button { text, active }, true);
    };
    let area = out.row(ROW);
    let width = area.width / 3.0;
    let places = [0.0, 1.0, 2.0].map(|at| RectD {
        x: area.x + width * at,
        width,
        ..area
    });
    for ((code, mode), rect) in (AUTO_CODE..).zip(MODES).zip(places) {
        button(out, code, rect, UprightText::AutoButton(mode), false);
    }
    let area = out.row(ROW);
    button(out, GUIDE_CODE, area, UprightText::Button, snapshot.guiding.is_some());
    let Some(line) = &snapshot.guiding else {
        return;
    };
    let area = out.row(ROW);
    let width = area.width / 2.0;
    button(out, DONE_CODE, RectD { width, ..area }, UprightText::Done, false);
    button(
        out,
        CLEAR_CODE,
        RectD {
            x: area.x + width,
            width,
            ..area
        },
        UprightText::Clear,
        false,
    );
    out.label(target.index(LINE_CODE), line.clone());
    // A line longer than the panel is cut.
    out.tooltip(target.index(LINE_CODE), line.clone());
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (target, code) = develop::hit(outcome, snapshot.target.as_ref())?;
    let command = match (code, outcome) {
        (GUIDE_CODE, Outcome::Click { .. }) => Command::Guided,
        (DONE_CODE, Outcome::Click { .. }) => Command::Done,
        (CLEAR_CODE, Outcome::Click { .. }) => Command::ClearLines,
        (AUTO_CODE..=7, Outcome::Click { .. }) => Command::Auto(*MODES.get(usize::try_from(code - AUTO_CODE).ok()?)?),
        _ => Command::Slider(look_rows::command(code, *outcome, item)?),
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    if let Command::Slider(command) = action.command {
        return look_rows::apply(vm, &action.target, command);
    }
    // The scene on screen may be older than a photo change or a removed line.
    let Some((photo, epoch)) = action.target.live(vm) else {
        return ChangeSet::default();
    };
    match action.command {
        Command::Guided => vm.toggle_guided_upright(photo, epoch),
        Command::Done => vm.finish_guided_upright(),
        Command::ClearLines => vm.clear_guides(photo, epoch),
        Command::Auto(mode) => vm.auto_adjust(photo, epoch, AutoKind::Upright(mode)),
        Command::Slider(_) => ChangeSet::default(),
    }
}
