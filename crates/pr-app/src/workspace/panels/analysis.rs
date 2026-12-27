//! Rust-only (no C# counterpart): the "AI analysis (Claude API)" panel. It draws [`AnalysisView`] and passes each
//! click on as one command; whether anything is sent is decided by the view model, which asks first.

use pr_core::analysis::models::{AnalysisKind, AnalysisModel, COMPARE_MAX, COMPARE_MIN};
use pr_core::text::untrusted::clean_text;

use crate::input::primitives::RectD;
use crate::localization::analysis_texts::{self, PanelText};
use crate::viewmodels::main::{
    AnalysisDescriptionView, AnalysisView, AnalysisViewState, ChangeSet, MainViewModel, Revisions,
};
use crate::workspace::builder::{BAR, CHAR_WIDTH, PAD, PanelBuilder, ROW, WHOLE_LINES, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indexes of the keyword rows are below this, those of the comparison rows from it on.
const HASHED: u32 = 0x1000_0000;

/// The fixed items.
const TURN_ON: u32 = 0x3000_0000;
const TURN_OFF: u32 = 0x3000_0001;
const COPY_COMMAND: u32 = 0x3000_0002;
const CHECK_AGAIN: u32 = 0x3000_0003;
const MODEL: u32 = 0x3000_0004;
const LIMIT: u32 = 0x3000_0005;
const DESCRIBE: u32 = 0x3000_0006;
const COMPARE: u32 = 0x3000_0007;
const STOP: u32 = 0x3000_0008;
const ADD_KEYWORDS: u32 = 0x3000_0009;
const SET_STARS: u32 = 0x3000_000A;
const DELETE: u32 = 0x3000_000B;
const ALL_KEYWORDS: u32 = 0x3000_000C;
const ALL_STARS: u32 = 0x3000_000D;
const DELETE_ALL: u32 = 0x3000_000E;
const BAR_ROW: u32 = 0x3000_000F;
const READING: u32 = 0x3000_0010;
const TECHNICAL_HEAD: u32 = 0x3000_0011;
const IMPRESSION_HEAD: u32 = 0x3000_0012;
const RANKING: u32 = 0x3000_0013;
const SPENT: u32 = 0x3000_0014;
const MODEL_LINE: u32 = 0x3000_0015;
const SET_TEXT: u32 = 0x3000_0016;
const ALL_TEXT: u32 = 0x3000_0017;
const MONTH_LIMIT: u32 = 0x3000_0018;

/// The wrapped texts, three indexes each, see [`block`].
const DAMAGED: u32 = 0;
const OFF: u32 = 1;
const PROBLEM: u32 = 2;
const STAGE: u32 = 3;
const PRICE: u32 = 4;
const FAILURE: u32 = 5;
const HINT: u32 = 6;
const TITLE: u32 = 7;
const CAPTION: u32 = 8;
const TECHNICAL: u32 = 9;
const AESTHETIC: u32 = 10;
const RATINGS_OFF: u32 = 11;
const SUMMARY: u32 = 12;
const NOTE: u32 = 13;
const SENT_NUMBERS: u32 = 14;
const RESULTS_PROBLEM: u32 = 15;
/// Plus the place of the sentence of the key help.
const HELP: u32 = 100;
/// Plus the place in the ranking.
const REASON: u32 = 200;
/// Plus the place of the line about this month.
const MONTH: u32 = 20;

/// The box of a check row and its gap, DIP.
const CHECK_INSET: f64 = 18.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without a backend: no items.
    pub view: Option<AnalysisView>,
    /// Ratings and keywords can be written.
    pub ratings: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    TurnOn,
    TurnOff,
    CopyCommand,
    CheckAgain,
    Model(AnalysisModel),
    Limit,
    MonthLimit,
    Describe,
    Compare,
    Stop,
    Toggle { photo: String, word: String },
    AddKeywords(String),
    SetStars(String),
    SetText(String),
    Delete(String),
    DeleteAll,
    AllKeywords,
    AllStars,
    AllText,
    Show(String),
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        view: vm.analysis_view(),
        ratings: vm.rating_enabled(),
    }
}

pub(crate) fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.analysis_want(visible)
}

/// The item index of the check row of a keyword.
pub fn keyword_index(word: &str) -> u32 {
    hashed_index(word, HASHED)
}

/// The item index of the comparison row of a photo.
pub fn rank_index(path: &str) -> u32 {
    HASHED | hashed_index(path, HASHED)
}

fn block(at: u32) -> [u32; 3] {
    let first = 0x4000_0000 + 3 * at;
    [first, first + 1, first + 2]
}

/// The characters of a row that has `inset` DIP taken.
fn width_of(out: &PanelBuilder<'_>, inset: f64) -> usize {
    // Not negative, and far below `usize::MAX`.
    ((out.area().width - 2.0 * PAD - inset).max(0.0) / CHAR_WIDTH) as usize
}

/// `text` in at most `width` characters.
fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(width.saturating_sub(1)).collect();
    short.push('\u{2026}');
    short
}

fn wrapped(out: &mut PanelBuilder<'_>, at: u32, text: &str) {
    if !text.is_empty() {
        out.wrapped_label(block(at), text);
    }
}

/// A text shown to its end, for answers and notes.
fn whole(out: &mut PanelBuilder<'_>, at: u32, text: &str) {
    if !text.is_empty() {
        // Above every `block`; `at` is below a few hundred.
        out.whole_label(0x5000_0000 + at * WHOLE_LINES, text);
    }
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Button { text, active: false }, enabled);
}

fn comparable(count: usize) -> bool {
    (COMPARE_MIN..=COMPARE_MAX).contains(&count)
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    let language = out.language().to_owned();
    let text = |text: PanelText| analysis_texts::panel(&language, text);
    // A closed section is not wanted, so its header cannot wait for the content.
    out.keep_header(text(PanelText::Title));
    if let Some(damaged) = &view.damaged {
        wrapped(out, DAMAGED, damaged);
    }
    if let Some(problem) = &view.results_problem {
        whole(out, RESULTS_PROBLEM, problem);
    }
    match &view.state {
        AnalysisViewState::Loading => out.label(READING, text(PanelText::Reading)),
        AnalysisViewState::Off => {
            wrapped(out, OFF, &text(PanelText::Off));
            button(out, TURN_ON, text(PanelText::TurnOn), view.damaged.is_none());
        }
        AnalysisViewState::NoKey { help, .. } => {
            // A block for each sentence: one of three lines would cut most of the help off.
            let sentences = help.split_inclusive(". ").map(str::trim);
            for (at, sentence) in (HELP..).zip(sentences) {
                wrapped(out, at, sentence);
            }
            button(out, COPY_COMMAND, text(PanelText::CopyCommand), true);
            button(out, CHECK_AGAIN, text(PanelText::CheckAgain), true);
            button(out, TURN_OFF, text(PanelText::TurnOff), true);
        }
        AnalysisViewState::KeyProblem(problem) => {
            wrapped(out, PROBLEM, problem);
            button(out, COPY_COMMAND, text(PanelText::CopyCommand), true);
            button(out, CHECK_AGAIN, text(PanelText::CheckAgain), true);
            button(out, TURN_OFF, text(PanelText::TurnOff), true);
        }
        AnalysisViewState::Ready {
            count,
            model,
            price,
            limit,
            month_limit,
            month,
        } => {
            let full = analysis_texts::model_button(&language, model.name(), *model);
            // The maker's name goes first when the prices would not fit beside the whole name.
            let shown = if full.chars().count() <= width_of(out, 0.0) {
                full.clone()
            } else {
                let name = model.name();
                let name = name.strip_prefix("Claude ").unwrap_or(name);
                analysis_texts::model_button(&language, name, *model)
            };
            button(out, MODEL, shown, true);
            out.tooltip(MODEL, format!("{full}\n{}", text(PanelText::ModelTip)));
            button(out, LIMIT, analysis_texts::limit_button(&language, limit), true);
            let monthly = analysis_texts::month_limit_button(&language, month_limit);
            button(out, MONTH_LIMIT, monthly, true);
            for (at, line) in (MONTH..).zip(month) {
                whole(out, at, line);
            }
            wrapped(out, PRICE, price);
            let rect = out.row(ROW);
            let kind = ItemKind::Primary {
                text: analysis_texts::describe_button(&language, *count),
            };
            out.push(DESCRIBE, rect, kind, *count > 0);
            let compare = analysis_texts::compare_button(&language, *count);
            button(out, COMPARE, compare, comparable(*count));
            out.tooltip(COMPARE, text(PanelText::CompareTip));
            if view.key_rejected {
                button(out, COPY_COMMAND, text(PanelText::CopyCommand), true);
            }
            button(out, TURN_OFF, text(PanelText::TurnOff), true);
        }
        AnalysisViewState::Running {
            done,
            total,
            stage,
            spent,
        } => {
            let bar = out.row(BAR);
            let kind = ItemKind::Progress {
                fraction: (*total > 0).then(|| (*done as f64 / *total as f64).min(1.0) as f32),
            };
            out.push(BAR_ROW, bar, kind, true);
            // Three rows for every stage, so that Stop does not move between them.
            out.reserved_label(block(STAGE), Some(stage));
            out.label(SPENT, analysis_texts::spent(&language, spent));
            button(out, STOP, text(PanelText::Stop), true);
        }
    }
    let described = view.photo.as_ref().and_then(|photo| photo.result.as_ref());
    if let Some(failure) = view.photo.as_ref().and_then(|photo| photo.failure.as_ref()) {
        whole(out, FAILURE, failure);
    }
    if let Some(result) = described {
        build_result(result, snapshot.ratings, out);
    }
    if view.analysed > 1 && !matches!(view.state, AnalysisViewState::Running { .. }) {
        for (index, label, tip) in [
            (ALL_KEYWORDS, PanelText::AllKeywords, PanelText::AllKeywordsTip),
            (ALL_STARS, PanelText::AllStars, PanelText::AllStarsTip),
            (ALL_TEXT, PanelText::AllText, PanelText::AllTextTip),
        ] {
            button(out, index, text(label), snapshot.ratings);
            out.tooltip(index, text(tip));
        }
        if !snapshot.ratings && described.is_none() {
            wrapped(out, RATINGS_OFF, &text(PanelText::RatingsOff));
        }
    }
    build_comparison(view, out);
    if let Some(note) = &view.note {
        whole(out, NOTE, note);
    }
    if view.stored {
        button(out, DELETE_ALL, text(PanelText::DeleteAll), true);
    }
}

/// The stored result of the photo on screen.
fn build_result(result: &AnalysisDescriptionView, ratings: bool, out: &mut PanelBuilder<'_>) {
    let language = out.language().to_owned();
    let text = |text: PanelText| analysis_texts::panel(&language, text);
    wrapped(out, HINT, &text(PanelText::Suggestions));
    whole(out, TITLE, &result.title);
    whole(out, CAPTION, &result.caption);
    if !result.title.is_empty() || !result.caption.is_empty() {
        button(out, SET_TEXT, text(PanelText::SetText), ratings && result.new_text);
    }
    for (head, label, at, body) in [
        (TECHNICAL_HEAD, PanelText::Technical, TECHNICAL, &result.technical),
        (IMPRESSION_HEAD, PanelText::Impression, AESTHETIC, &result.aesthetic),
    ] {
        if !body.is_empty() {
            out.label(head, text(label));
            whole(out, at, body);
        }
    }
    let width = width_of(out, CHECK_INSET);
    for keyword in &result.keywords {
        let index = keyword_index(&keyword.word);
        let rect = out.row(ROW);
        let kind = ItemKind::Check {
            text: fit(&keyword.word, width),
            checked: keyword.ticked || keyword.present,
        };
        out.push(index, rect, kind, !keyword.present);
        out.tooltip(index, keyword.word.clone());
    }
    if !result.keywords.is_empty() {
        let any = result.keywords.iter().any(|keyword| keyword.ticked && !keyword.present);
        button(out, ADD_KEYWORDS, text(PanelText::AddKeywords), ratings && any);
    }
    if (1..=5).contains(&result.rating) {
        let stars = analysis_texts::stars_button(&language, result.rating);
        button(out, SET_STARS, stars, ratings);
    }
    if !ratings {
        wrapped(out, RATINGS_OFF, &text(PanelText::RatingsOff));
    }
    let made = format!("{} \u{b7} {}", result.model, result.date);
    let width = width_of(out, 0.0);
    out.label(MODEL_LINE, fit(&made, width));
    out.tooltip(MODEL_LINE, made);
    button(out, DELETE, text(PanelText::DeleteResult), true);
}

/// The ranking of the last comparison, the best first.
fn build_comparison(view: &AnalysisView, out: &mut PanelBuilder<'_>) {
    if view.comparison.is_empty() {
        return;
    }
    let language = out.language().to_owned();
    out.label(RANKING, analysis_texts::panel(&language, PanelText::Ranking));
    let width = width_of(out, 0.0);
    for (place, row) in (1_u32..).zip(&view.comparison) {
        let leaf = row.path.rsplit(['\\', '/']).next().unwrap_or_default();
        let name = clean_text(leaf, usize::MAX);
        let index = rank_index(&row.path);
        let rect = out.row(ROW);
        let kind = ItemKind::Row {
            text: fit(
                &format!("{place}. {} {name}", analysis_texts::sent_label(&language, row.sent)),
                width,
            ),
        };
        out.push(index, rect, kind, row.listed);
        out.tooltip(index, name);
        whole(out, REASON + place, &row.reason);
    }
    let numbers = analysis_texts::panel(&language, PanelText::SentNumbers);
    wrapped(out, SENT_NUMBERS, &numbers);
    whole(out, SUMMARY, &view.summary);
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    let photo = view
        .photo
        .as_ref()
        .and_then(|photo| Some((&photo.path, photo.result.as_ref()?)));
    match id.index {
        TURN_ON => Some(Action::TurnOn),
        TURN_OFF => Some(Action::TurnOff),
        COPY_COMMAND => Some(Action::CopyCommand),
        CHECK_AGAIN => Some(Action::CheckAgain),
        MODEL => match view.state {
            AnalysisViewState::Ready { model, .. } => {
                let mut after = AnalysisModel::ALL.into_iter().cycle().skip_while(|&m| m != model);
                after.nth(1).map(Action::Model)
            }
            _ => None,
        },
        LIMIT => Some(Action::Limit),
        MONTH_LIMIT => Some(Action::MonthLimit),
        DESCRIBE => Some(Action::Describe),
        COMPARE => match view.state {
            AnalysisViewState::Ready { count, .. } => comparable(count).then_some(Action::Compare),
            _ => None,
        },
        STOP => Some(Action::Stop),
        ADD_KEYWORDS => photo.map(|(path, _)| Action::AddKeywords(path.clone())),
        SET_STARS => photo.map(|(path, _)| Action::SetStars(path.clone())),
        SET_TEXT => photo.map(|(path, _)| Action::SetText(path.clone())),
        DELETE => photo.map(|(path, _)| Action::Delete(path.clone())),
        DELETE_ALL => Some(Action::DeleteAll),
        ALL_KEYWORDS => Some(Action::AllKeywords),
        ALL_STARS => Some(Action::AllStars),
        ALL_TEXT => Some(Action::AllText),
        index => {
            let word = photo.and_then(|(path, result)| {
                let keyword = result
                    .keywords
                    .iter()
                    .find(|keyword| !keyword.present && keyword_index(&keyword.word) == index)?;
                Some(Action::Toggle {
                    photo: path.clone(),
                    word: keyword.word.clone(),
                })
            });
            word.or_else(|| {
                let row = view.comparison.iter().find(|row| rank_index(&row.path) == index)?;
                Some(Action::Show(row.path.clone()))
            })
        }
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::TurnOn => vm.analysis_set_enabled(true),
        Action::TurnOff => vm.analysis_set_enabled(false),
        Action::CopyCommand => vm.analysis_copy_key_command(),
        Action::CheckAgain => vm.analysis_check_key(),
        Action::Model(model) => vm.analysis_set_model(*model),
        Action::Limit => vm.analysis_cycle_limit(),
        Action::MonthLimit => vm.analysis_cycle_month_limit(),
        Action::Describe => vm.analysis_start(AnalysisKind::Describe),
        Action::Compare => vm.analysis_start(AnalysisKind::Compare),
        Action::Stop => vm.analysis_cancel(),
        Action::Toggle { photo, word } => vm.analysis_toggle_keyword(photo, word),
        Action::AddKeywords(photo) => vm.analysis_apply_keywords(photo),
        Action::SetStars(photo) => vm.analysis_apply_rating(photo),
        Action::SetText(photo) => vm.analysis_apply_text(photo),
        Action::Delete(photo) => vm.analysis_forget(Some(photo)),
        Action::DeleteAll => vm.analysis_forget_all(),
        Action::AllKeywords => vm.analysis_apply_all_keywords(),
        Action::AllStars => vm.analysis_apply_all_ratings(),
        Action::AllText => vm.analysis_apply_all_text(),
        Action::Show(photo) => vm.analysis_show(photo),
    }
}
