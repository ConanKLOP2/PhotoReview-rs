//! Rust-only (no C# counterpart): the rows of the AI tools that several Develop panels share: the question about a
//! missing model, the progress of a job and what it said; also their wrapped texts and full-width buttons.

use crate::localization::ai_texts::{self, AiText};
use crate::viewmodels::main::AiPanelView;
use crate::workspace::builder::{BAR, PanelBuilder, ROW};
use crate::workspace::panels::develop::Target;
use crate::workspace::scene::ItemKind;

/// The item codes, the same in every panel that shows these rows.
pub(super) const DOWNLOAD_CODE: u32 = 182;
pub(super) const INSTALL_CODE: u32 = 183;
pub(super) const AI_CANCEL_CODE: u32 = 184;
/// The first of the three rows of each wrapped text.
const PROGRESS_CODE: u32 = 192;
const NOTE_CODE: u32 = 195;
/// The bar of a running task.
const BAR_CODE: u32 = 198;
/// Three rows for each line of the question about a model.
const OFFER_CODE: u32 = 200;
/// The lines of the question: its title, those of [`ai_texts::offer_lines`] and how long the job takes.
const OFFER_LINES: u32 = 7;
/// One past the last code of the question.
pub(super) const OFFER_END: u32 = OFFER_CODE + 3 * OFFER_LINES;

/// Three rows for a text that may be longer than the panel is wide; no row for those not needed.
pub(super) fn wrapped(out: &mut PanelBuilder<'_>, target: &Target, first: u32, text: &str) {
    out.wrapped_label([first, first + 1, first + 2].map(|code| target.index(code)), text);
}

/// A full-width button.
pub(super) fn wide_button(out: &mut PanelBuilder<'_>, id: u32, text: AiText) {
    let area = out.row(ROW);
    let text = ai_texts::text_for(out.language(), text);
    out.push(id, area, ItemKind::Button { text, active: false }, true);
}

/// The full-width main button of a panel.
pub(super) fn primary_button(out: &mut PanelBuilder<'_>, id: u32, text: AiText, enabled: bool) {
    let area = out.row(ROW);
    let text = ai_texts::text_for(out.language(), text);
    out.push(id, area, ItemKind::Primary { text }, enabled);
}

/// The question about a missing model, the progress of a job and what it said.
pub(super) fn build_ai_status(ai: &AiPanelView, target: &Target, out: &mut PanelBuilder<'_>) {
    if let Some(offer) = &ai.offer {
        for (first, line) in (OFFER_CODE..).step_by(3).zip(&offer.lines) {
            wrapped(out, target, first, line);
        }
        if offer.download {
            primary_button(out, target.index(DOWNLOAD_CODE), AiText::Download, true);
        }
        wide_button(out, target.index(INSTALL_CODE), AiText::InstallFromFile);
        wide_button(out, target.index(AI_CANCEL_CODE), AiText::Cancel);
    }
    // A progress without Cancel is a rebuild: the RAW panel draws it in the room it keeps at its end.
    if let Some(progress) = ai.progress.as_ref().filter(|progress| progress.cancel) {
        let bar = out.row(BAR);
        let kind = ItemKind::Progress {
            fraction: progress.fraction,
        };
        out.push(target.index(BAR_CODE), bar, kind, true);
        // Three rows for every stage, so that Cancel does not move between them.
        let ids = [PROGRESS_CODE, PROGRESS_CODE + 1, PROGRESS_CODE + 2].map(|code| target.index(code));
        out.reserved_label(ids, Some(&progress.text));
        wide_button(out, target.index(AI_CANCEL_CODE), AiText::Cancel);
    }
    if let Some(note) = &ai.note {
        wrapped(out, target, NOTE_CODE, note);
    }
}
