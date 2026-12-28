//! Rust-only (no C# counterpart): the "Proof" panel of Develop: soft proofing and monitor colour management.

use pr_core::settings::colour_settings::RenderingIntent;

use crate::coordinators::proof::{ProofCommand, ProofView};
use crate::input::primitives::RectD;
use crate::localization::proof_texts;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

const ON: u32 = 0;
const CHOOSE: u32 = 1;
const BLACK_POINT: u32 = 2;
const PAPER: u32 = 3;
const WARNING: u32 = 4;
const MONITOR: u32 = 5;
/// The intent buttons, in the order of [`INTENTS`].
const INTENT: u32 = 0x10;
const INTENTS: [RenderingIntent; 4] = [
    RenderingIntent::Perceptual,
    RenderingIntent::Relative,
    RenderingIntent::Saturation,
    RenderingIntent::Absolute,
];
const PROFILE: [u32; 3] = [0x20, 0x21, 0x22];
const INTENT_TITLE: u32 = 0x30;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// `None` without a colour engine or before its settings are read: the panel has no items.
    pub view: Option<ProofView>,
}

pub type Action = ProofCommand;

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot { view: vm.proof_view() }
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: String, active: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Button { text, active }, true);
    // A long text is cut in the button.
    let tip = match index {
        BLACK_POINT => proof_texts::black_point(out.language()),
        PAPER => proof_texts::paper(out.language()),
        MONITOR => proof_texts::monitor(out.language()),
        _ => return,
    };
    out.tooltip(index, tip);
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    let language = out.language().to_owned();
    out.section(proof_texts::panel(&language));
    button(out, ON, proof_texts::proof_on(&language), view.on);
    let profile = view.profile.as_ref().map_or_else(
        || proof_texts::no_profile(&language),
        |name| proof_texts::badge(&language, name),
    );
    out.wrapped_label(PROFILE, &profile);
    button(out, CHOOSE, proof_texts::choose(&language), false);
    out.label(INTENT_TITLE, proof_texts::intent_title(&language));
    for (first, pair) in (0u32..).step_by(2).zip(INTENTS.chunks(2)) {
        let row = out.row(ROW);
        let width = ((row.width - GAP) / 2.0).max(0.0);
        for (column, &intent) in (0u32..).zip(pair) {
            let rect = RectD {
                x: row.x + f64::from(column) * (width + GAP),
                width,
                ..row
            };
            let text = proof_texts::intent(&language, intent);
            let active = view.intent == intent;
            out.push(INTENT + first + column, rect, ItemKind::Button { text, active }, true);
        }
    }
    button(out, BLACK_POINT, proof_texts::black_point(&language), view.black_point);
    button(out, PAPER, proof_texts::paper(&language), view.simulate_paper);
    button(out, WARNING, proof_texts::warning(&language), view.warn_gamut);
    button(out, MONITOR, proof_texts::monitor(&language), view.manage);
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    snapshot.view.as_ref()?;
    Some(match id.index {
        ON => ProofCommand::Toggle,
        CHOOSE => ProofCommand::Choose,
        BLACK_POINT => ProofCommand::BlackPoint,
        PAPER => ProofCommand::Paper,
        WARNING => ProofCommand::Warning,
        MONITOR => ProofCommand::Monitor,
        index => {
            let at = usize::try_from(index.checked_sub(INTENT)?).ok()?;
            ProofCommand::Intent(*INTENTS.get(at)?)
        }
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.proof_command(*action)
}
