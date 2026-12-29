//! Rust-only (no C# counterpart): the Keywords panel. The words of the photo on screen or of the selection, a button to
//! add words and the words of the folder as suggestions. Nothing is read by showing it, except the sidecars of the
//! selected photos that are not known yet. The words of a selection are counted in `want` and kept: walking a large one
//! at every read would block the keys.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pr_core::catalog::natural_cmp::compare_natural;
use pr_core::text::ignore_case_key;

use crate::input::primitives::RectD;
use crate::localization::keyword_texts;
use crate::menus::library::shorten;
use crate::viewmodels::main::{ChangeSet, KeywordTarget, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

/// The most words of the target photos listed, and the most suggestions.
const MAX_ROWS: usize = 30;
const MAX_SUGGESTIONS: usize = 12;

/// The item indexes of the fixed rows; those of the words are below them.
const ADD: u32 = 0x8000_0000;
const NOTICE: u32 = 0x8000_0001;
const NONE: u32 = 0x8000_0002;
const MORE: u32 = 0x8000_0003;
const UNREAD: u32 = 0x8000_0004;
const SUGGESTIONS: u32 = 0x8000_0005;

/// One word of the target photos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub word: String,
    /// How many of the target photos have it.
    pub have: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` with ratings off, without a metadata writer or without a photo: no items.
    pub target: Option<Arc<KeywordTarget>>,
    pub rows: Vec<Row>,
    /// Words beyond the rows.
    pub more: usize,
    /// Photos of the target.
    pub total: usize,
    /// Selected photos whose sidecar is not read yet.
    pub unread: usize,
    /// The keywords of the one photo cannot be read, so they are not changed.
    pub refused: bool,
    pub suggestions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Add,
    Set {
        target: Arc<KeywordTarget>,
        word: String,
        on: bool,
    },
}

/// What the words of the target photos come to.
#[derive(Debug, Clone, Default, PartialEq)]
struct Counted {
    target: Option<Arc<KeywordTarget>>,
    rows: Vec<Row>,
    more: usize,
    unread: usize,
    refused: bool,
    /// By case-folded word, what every target photo has: not suggested.
    everywhere: Arc<HashSet<String>>,
}

/// Folder load, list, selection, selected photos, library values and keyword values a selection was counted for. Not
/// the photo on screen or a rating: they change neither.
type CountKey = (i64, i32, u64, usize, u64, u64);

/// The words of the folder, for the suggestions (the most used first), and those of the selection.
#[derive(Debug, Default)]
pub struct State {
    /// Folder load and keyword revision the words were counted for.
    counted: Option<(i64, u64)>,
    words: Vec<(String, usize)>,
    /// The one photo the panel was last read for, see `MainViewModel::lone_keyword_photo`.
    shown: Option<String>,
    /// Revisions the unread selected photos were last asked for.
    asked: Option<(i64, i32, u64, u64, u64)>,
    selection: Option<(CountKey, Counted)>,
    counts: u64,
    recounts: u64,
    asks: u64,
}

impl State {
    /// How often the folder's words were counted.
    pub fn recounts(&self) -> u64 {
        self.recounts
    }

    /// How often the words of a selection were counted.
    pub fn counts(&self) -> u64 {
        self.counts
    }

    /// How often the index was asked for the selected photos.
    pub fn asks(&self) -> u64 {
        self.asks
    }
}

pub fn key(revisions: &Revisions) -> Option<Revisions> {
    let mut result = Revisions {
        folder: revisions.folder,
        list: revisions.list,
        index: revisions.index,
        language: revisions.language,
        library: revisions.library,
        rating: revisions.rating,
        selection: revisions.selection,
        ..Revisions::default()
    };
    let own = PanelKind::Keywords as usize;
    result.panels[own] = revisions.panels[own];
    Some(result)
}

fn count_key(vm: &MainViewModel) -> CountKey {
    let revisions = vm.workspace_revisions();
    (
        revisions.folder,
        revisions.list,
        revisions.selection,
        vm.selected_count(),
        revisions.library,
        vm.keyword_values_revision(),
    )
}

fn count_words(vm: &MainViewModel) -> Counted {
    let Some(target) = vm.keyword_target() else {
        return Counted::default();
    };
    let total = target.photos.len();
    let mut unread = 0;
    let mut refused = false;
    // By case-folded word: the first spelling and how many photos have it.
    let mut words: HashMap<String, Row> = HashMap::new();
    let mut count = |list: &[String]| {
        for word in list {
            words
                .entry(ignore_case_key(word))
                .or_insert_with(|| Row {
                    word: word.clone(),
                    have: 0,
                })
                .have += 1;
        }
    };
    if let [photo] = target.photos.as_slice() {
        let values = vm.metadata_value(photo);
        refused = values.keywords_refused;
        count(&values.keywords);
    } else {
        for photo in &target.photos {
            match vm.indexed_keywords(photo) {
                Some(list) => count(&list),
                None => unread += 1,
            }
        }
    }
    let everywhere = words
        .iter()
        .filter(|(_, row)| row.have == total)
        .map(|(key, _)| key.clone())
        .collect();
    let mut rows: Vec<Row> = words.into_values().collect();
    // The second comparison orders words that compare equal, so the map's order never shows.
    rows.sort_by(|a, b| compare_natural(&a.word, &b.word).then_with(|| a.word.cmp(&b.word)));
    let more = rows.len().saturating_sub(MAX_ROWS);
    rows.truncate(MAX_ROWS);
    Counted {
        target: Some(Arc::new(target)),
        rows,
        more,
        unread,
        refused,
        everywhere: Arc::new(everywhere),
    }
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    if !vm.rating_enabled() {
        return Snapshot::default();
    }
    let state = &vm.panel_states().keywords;
    let counted = match &state.selection {
        Some((key, counted)) if vm.selected_count() > 0 && *key == count_key(vm) => counted.clone(),
        _ => count_words(vm),
    };
    let Some(target) = counted.target else {
        return Snapshot::default();
    };
    let suggestions = if counted.refused {
        Vec::new()
    } else {
        state
            .words
            .iter()
            .filter(|(word, _)| !counted.everywhere.contains(&ignore_case_key(word)))
            .take(MAX_SUGGESTIONS)
            .map(|(word, _)| word.clone())
            .collect()
    };
    Snapshot {
        total: target.photos.len(),
        target: Some(target),
        rows: counted.rows,
        more: counted.more,
        unread: counted.unread,
        refused: counted.refused,
        suggestions,
    }
}

fn row_index(word: &str) -> u32 {
    hashed_index(&format!("have:{word}"), ADD)
}

fn suggestion_index(word: &str) -> u32 {
    hashed_index(&format!("sug:{word}"), ADD)
}

/// A line of text that may be cut off, with the whole of it on hover.
fn note(out: &mut PanelBuilder<'_>, index: u32, text: String) {
    out.label(index, text.clone());
    out.tooltip(index, text);
}

fn check(out: &mut PanelBuilder<'_>, index: u32, text: String, checked: bool, tip: &str) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Check { text, checked }, true);
    out.tooltip(index, tip.to_owned());
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if snapshot.target.is_none() {
        return;
    }
    let language = out.language().to_owned();
    out.section(keyword_texts::panel_title(&language));
    if snapshot.refused {
        note(out, NOTICE, keyword_texts::unreadable(&language));
    }
    for row in &snapshot.rows {
        let all = row.have == snapshot.total;
        let word = shorten(&row.word);
        let text = if all {
            word
        } else {
            format!("{word} ({}/{})", row.have, snapshot.total)
        };
        check(out, row_index(&row.word), text, all, &row.word);
    }
    if snapshot.rows.is_empty() && !snapshot.refused && snapshot.unread == 0 {
        out.label(NONE, keyword_texts::none(&language));
    }
    if snapshot.more > 0 {
        out.label(MORE, keyword_texts::more(&language, snapshot.more));
    }
    if snapshot.unread > 0 {
        note(out, UNREAD, keyword_texts::unread(&language, snapshot.unread));
    }
    let rect = out.row(ROW);
    let kind = ItemKind::Button {
        text: keyword_texts::add_button(&language),
        active: false,
    };
    out.push(ADD, rect, kind, !snapshot.refused);
    if !snapshot.suggestions.is_empty() {
        out.label(SUGGESTIONS, keyword_texts::suggestions(&language));
        for word in &snapshot.suggestions {
            check(out, suggestion_index(word), shorten(word), false, word);
        }
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let target = snapshot.target.as_ref()?;
    if id.index == ADD {
        return (!snapshot.refused).then_some(Action::Add);
    }
    let (word, on) = snapshot
        .rows
        .iter()
        .find(|row| row_index(&row.word) == id.index)
        .map(|row| (&row.word, row.have != snapshot.total))
        .or_else(|| {
            snapshot
                .suggestions
                .iter()
                .find(|word| suggestion_index(word) == id.index)
                .map(|word| (word, true))
        })?;
    Some(Action::Set {
        target: Arc::clone(target),
        word: word.clone(),
        on,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::Add => vm.prompt_keywords(),
        Action::Set { target, word, on } => vm.set_keyword(target, word, *on),
    }
}

/// Has the panel read again for another photo, counts the folder's words again when they may have changed (not for
/// another photo on screen or a rating: that is slow on a large folder), counts those of a selection likewise, and asks
/// the index for the selected photos it does not know.
pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    let mut result = ChangeSet::default();
    if !visible || !vm.rating_enabled() {
        return result;
    }
    let shown = vm.lone_keyword_photo();
    if vm.panel_states().keywords.shown != shown {
        vm.panel_states_mut().keywords.shown = shown;
        result.merge(vm.note_panel_data(PanelKind::Keywords));
    }
    let revisions = vm.workspace_revisions();
    let words_revision = vm.keyword_values_revision();
    let counted = Some((revisions.folder, words_revision));
    if vm.panel_states().keywords.counted != counted {
        let mut words = vm.folder_keywords();
        // The order of the suggestions, sorted once: a read only filters it.
        words.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| compare_natural(&a.0, &b.0)));
        let state = &mut vm.panel_states_mut().keywords;
        state.counted = counted;
        state.recounts = state.recounts.wrapping_add(1);
        if state.words != words {
            state.words = words;
            result.merge(vm.note_panel_data(PanelKind::Keywords));
        }
    }
    if vm.selected_count() > 0 {
        let key = count_key(vm);
        let held = vm.panel_states().keywords.selection.as_ref();
        if held.is_none_or(|(held, _)| *held != key) {
            let counted = count_words(vm);
            let state = &mut vm.panel_states_mut().keywords;
            state.counts = state.counts.wrapping_add(1);
            let changed = state.selection.as_ref().is_none_or(|(_, held)| *held != counted);
            state.selection = Some((key, counted));
            if changed {
                result.merge(vm.note_panel_data(PanelKind::Keywords));
            }
        }
    } else {
        vm.panel_states_mut().keywords.selection = None;
    }
    // Asked again after a write too: the written photos are unknown until something asks for them.
    let asked = Some((
        revisions.folder,
        revisions.list,
        revisions.selection,
        revisions.library,
        words_revision,
    ));
    let state = &vm.panel_states().keywords;
    let unread = state.selection.as_ref().is_some_and(|(_, counted)| counted.unread > 0);
    if unread && state.asked != asked && vm.request_keyword_values() {
        let state = &mut vm.panel_states_mut().keywords;
        state.asked = asked;
        state.asks = state.asks.wrapping_add(1);
    }
    result
}
