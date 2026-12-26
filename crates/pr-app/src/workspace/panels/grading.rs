//! Rust-only (no C# counterpart): the Colour grading panel of Develop: a tab for shadows, midtones, highlights and the
//! whole picture with its hue, saturation and luminance, and below them blending and balance.

use crate::input::primitives::RectD;
use crate::localization::look_texts::{self, LookText};
use crate::viewmodels::edit::{GradeAxis, GradeRange, LookField};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::look_rows::{self, LookRow};
use crate::workspace::scene::ItemKind;

/// The item id of the first tab; the other three follow it.
const TAB_CODE: u32 = 136;
/// Tabs in one line of the panel: four do not fit its width with their names.
const TABS_IN_LINE: usize = 2;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub target: Option<Target>,
    /// The tab shown.
    pub tab: GradeRange,
    /// Which tabs hold a value other than the neutral one, in the order of [`GradeRange::ALL`].
    pub edited: [bool; 4],
    /// The sliders of the shown tab, then blending and balance; empty without an open recipe.
    pub rows: Vec<LookRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Tab(GradeRange),
    Row(look_rows::Command),
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let tab = vm.grade_tab();
    let [hue, saturation, luminance] = GradeAxis::ALL.map(|axis| LookField::Grade(tab, axis));
    let fields = [
        hue,
        saturation,
        luminance,
        LookField::GradeBlending,
        LookField::GradeBalance,
    ];
    Snapshot {
        target: Some(target),
        tab,
        edited: GradeRange::ALL.map(|range| {
            GradeAxis::ALL.into_iter().any(|axis| {
                let field = LookField::Grade(range, axis);
                field.value(&recipe) != field.neutral()
            })
        }),
        rows: look_rows::rows(vm, &recipe, &fields),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(look_texts::text_for(out.language(), LookText::PanelGrading));
    let Some(target) = &snapshot.target else {
        return;
    };
    let tabs: Vec<(u32, GradeRange, bool)> = (0_u32..)
        .zip(GradeRange::ALL)
        .zip(snapshot.edited)
        .map(|((at, range), edited)| (at, range, edited))
        .collect();
    for line in tabs.chunks(TABS_IN_LINE) {
        let area = out.row(ROW);
        let width = ((area.width - GAP) / 2.0).max(0.0);
        for (&(at, range, edited), x) in line.iter().zip([area.x, area.right() - width]) {
            let mut text = look_texts::text_for(out.language(), LookText::Range(range));
            if edited {
                text.push_str(" •");
            }
            out.push(
                target.index(TAB_CODE + at),
                RectD { x, width, ..area },
                ItemKind::Button {
                    text,
                    active: range == snapshot.tab,
                },
                true,
            );
        }
    }
    for row in &snapshot.rows {
        look_rows::push(out, target, row);
    }
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let id = match *outcome {
        Outcome::Click { id, .. } | Outcome::Drag { id, .. } | Outcome::DragEnd { id, .. } => id,
        Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
        _ => return None,
    };
    let target = snapshot.target.as_ref()?;
    let code = target.code(id.index)?;
    let command = match look_rows::command(code, *outcome, item) {
        Some(command) => Command::Row(command),
        None if matches!(outcome, Outcome::Click { .. }) => {
            let at = usize::try_from(code.checked_sub(TAB_CODE)?).ok()?;
            Command::Tab(*GradeRange::ALL.get(at)?)
        }
        None => return None,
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
    match action.command {
        Command::Row(command) => look_rows::apply(vm, &action.target, command),
        // The scene on screen may be older than a photo change or a cancelled drag.
        Command::Tab(range) if vm.edit_gesture() == Some(*gesture) => vm.grade_choose(photo, *folder_epoch, range),
        Command::Tab(_) => ChangeSet::default(),
    }
}
