//! Rust-only (no C# counterpart): the saved filters of the Library. One row each with rename, edit and delete beside
//! it, a click shows its photos and a second one leaves it; below, saving the current filter and the rule editor.

use pr_core::library::searches::Scope;

use crate::input::primitives::RectD;
use crate::localization::search_texts::{self, SearchText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::main::{
    ChangeSet, DraftView, FoundRow, MainViewModel, Revisions, RuleField, SearchAction, SearchRow, SearchesView,
};
use crate::workspace::builder::{GAP, PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

/// The item indexes of the saved filters are below this; the fixed ones and those of the editor are above.
const NAMED: u32 = 0x4000_0000;
/// Plus `rule * PARTS + part`.
const RULE: u32 = 0x4000_0000;
/// Plus the place of the field.
const FIELD: u32 = 0x5000_0000;
const SAVE_CURRENT: u32 = 0x6000_0000;
const NEW: u32 = 0x6000_0001;
const NOTICE: u32 = 0x6000_0002;
const TITLE: u32 = 0x6000_0003;
const MATCH: u32 = 0x6000_0004;
const ADD: u32 = 0x6000_0005;
const SAVE: u32 = 0x6000_0006;
const CANCEL: u32 = 0x6000_0007;
const RUN_AGAIN: u32 = 0x6000_0008;
const SCOPE: u32 = 0x6000_0009;
const SCOPE_ADD: u32 = 0x6000_000A;
const BACK: u32 = 0x6000_000B;
/// Plus the place in the result's notes.
const FOUND: u32 = 0x6000_0010;
/// Plus the place of the folder of the draft.
const SCOPE_FOLDER: u32 = 0x6000_0100;

/// The items of one rule; the first is the name of its field.
const PARTS: u32 = 4;
const OPERATOR: u32 = 1;
const VALUE: u32 = 2;
const REMOVE: u32 = 3;

/// Side of the small buttons, DIP.
const BUTTON: f64 = 22.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without a store, a metadata index or a folder.
    pub view: Option<SearchesView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub folder_epoch: i64,
    pub action: SearchAction,
}

pub fn key(revisions: &Revisions) -> Option<Revisions> {
    let mut result = Revisions {
        folder: revisions.folder,
        list: revisions.list,
        collections: revisions.collections,
        language: revisions.language,
        library: revisions.library,
        ..Revisions::default()
    };
    let own = PanelKind::Searches as usize;
    result.panels[own] = revisions.panels[own];
    Some(result)
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        view: vm.saved_searches_view(),
    }
}

pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.want_saved_searches(visible);
    ChangeSet::default()
}

/// The item index of a button of the filter `name`: 0 the row, 1 rename, 2 edit, 3 delete.
pub fn row_index(name: &str, part: u8) -> u32 {
    hashed_index(&format!("{part}:{name}"), NAMED)
}

fn button(text: String) -> ItemKind {
    ItemKind::Button { text, active: false }
}

/// A full-width button with its text on hover, as the column may cut it off.
fn wide(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, button(text.clone()), enabled);
    out.tooltip(index, text);
}

fn build_row(row: &SearchRow, out: &mut PanelBuilder<'_>) {
    let language = out.language().to_owned();
    let rect = out.row(ROW);
    let mut text = row.name.clone();
    if let Some(count) = row.count {
        text = format!("{text} ({count})");
    }
    if row.missing_collection || !row.runnable {
        text = format!("\u{26A0} {text}");
    }
    let note = if row.newer {
        Some(SearchText::Newer)
    } else if !row.runnable {
        Some(SearchText::OtherFolders)
    } else if row.missing_collection {
        Some(SearchText::MissingCollection)
    } else {
        None
    };
    let tip = match note {
        Some(note) => format!("{text}: {}", search_texts::text(&language, note)),
        None => text.clone(),
    };
    let check = RectD {
        width: (rect.width - 3.0 * (BUTTON + GAP)).max(0.0),
        ..rect
    };
    let index = row_index(&row.name, 0);
    let kind = ItemKind::Check {
        text,
        checked: row.shown,
    };
    out.push(index, check, kind, row.runnable);
    out.tooltip(index, tip);
    for (part, place, glyph, label, enabled) in [
        (1, 3.0, "\u{270E}", SearchText::Rename, true),
        (2, 2.0, "\u{2699}", SearchText::Edit, row.runnable),
        (3, 1.0, "\u{2715}", SearchText::Delete, true),
    ] {
        let spot = RectD {
            x: rect.right() - place * BUTTON - (place - 1.0) * GAP,
            width: BUTTON,
            ..rect
        };
        let index = row_index(&row.name, part);
        out.push(index, spot, button(glyph.to_owned()), enabled);
        out.tooltip(index, search_texts::text(&language, label));
    }
}

fn build_draft(draft: &DraftView, out: &mut PanelBuilder<'_>) {
    let language = out.language().to_owned();
    let title = match &draft.name {
        Some(name) => search_texts::text(&language, SearchText::Editing { name }),
        None => search_texts::text(&language, SearchText::NewDraft),
    };
    out.label(TITLE, title.clone());
    out.tooltip(TITLE, title);
    wide(out, MATCH, search_texts::match_mode(&language, draft.match_mode), true);
    if let Some(scope) = &draft.scope {
        build_scope(scope, &language, out);
    }
    for (place, rule) in (0_u32..).zip(&draft.rules) {
        let first = RULE.saturating_add(place.saturating_mul(PARTS));
        let name = RuleField::of(rule).map(|field| search_texts::field(&language, field));
        out.label(first, name.unwrap_or_default());
        let rect = out.row(ROW);
        let rest = (rect.width - BUTTON - 2.0 * GAP).max(0.0);
        let left = rest * 0.45;
        let operator = search_texts::operator(&language, rule);
        out.push(
            first + OPERATOR,
            RectD { width: left, ..rect },
            button(operator.clone()),
            true,
        );
        out.tooltip(first + OPERATOR, operator);
        let value = search_texts::value(&language, rule);
        out.push(
            first + VALUE,
            RectD {
                x: rect.x + left + GAP,
                width: rest - left,
                ..rect
            },
            button(value.clone()),
            !value.is_empty(),
        );
        out.tooltip(first + VALUE, value);
        let remove = RectD {
            x: rect.right() - BUTTON,
            width: BUTTON,
            ..rect
        };
        out.push(first + REMOVE, remove, button("\u{2715}".to_owned()), true);
        out.tooltip(first + REMOVE, search_texts::text(&language, SearchText::Delete));
    }
    wide(out, ADD, search_texts::text(&language, SearchText::AddRule), true);
    if draft.choosing {
        for (place, field) in (0_u32..).zip(RuleField::ALL) {
            wide(out, FIELD + place, search_texts::field(&language, field), true);
        }
    }
    let rect = out.row(ROW);
    let half = ((rect.width - GAP) / 2.0).max(0.0);
    for (index, x, text, enabled) in [
        (SAVE, rect.x, SearchText::Save, !draft.rules.is_empty()),
        (CANCEL, rect.x + half + GAP, SearchText::Cancel, true),
    ] {
        let kind = button(search_texts::text(&language, text));
        out.push(index, RectD { x, width: half, ..rect }, kind, enabled);
    }
}

/// Where the draft looks: a button that changes it, then its folders, each removed by a click.
fn build_scope(scope: &Scope, language: &str, out: &mut PanelBuilder<'_>) {
    let kind = match scope {
        Scope::View => SearchText::ScopeView,
        Scope::Library => SearchText::ScopeLibrary,
        Scope::Folders(_) => SearchText::ScopeFolders,
    };
    wide(out, SCOPE, search_texts::text(language, kind), true);
    let Scope::Folders(folders) = scope else {
        return;
    };
    for (place, folder) in (0_u32..).zip(folders) {
        wide(out, SCOPE_FOLDER + place, format!("\u{2715} {folder}"), true);
    }
    let add = search_texts::text(language, SearchText::AddScopeFolder);
    wide(out, SCOPE_ADD, add, true);
}

/// What the result list on screen is missing, and the buttons that run its search once more and lead back.
fn build_found(found: &FoundRow, language: &str, out: &mut PanelBuilder<'_>) {
    let view = &found.view;
    let mut notes = vec![match &view.updated {
        Some(day) => search_texts::text(language, SearchText::Updated { day }),
        None => search_texts::text(language, SearchText::NeverUpdated),
    }];
    for (count, note) in [
        (view.not_read, SearchText::NotRead { count: view.not_read }),
        (view.missing, SearchText::Missing { count: view.missing }),
        (view.offline, SearchText::Offline { count: view.offline }),
        (view.unsearched, SearchText::Unsearched { count: view.unsearched }),
        (view.undecided, SearchText::Undecided { count: view.undecided }),
        (
            view.without_texts,
            SearchText::WithoutTexts {
                count: view.without_texts,
            },
        ),
        (found.changed, SearchText::Changed { count: found.changed }),
    ] {
        if count > 0 {
            notes.push(search_texts::text(language, note));
        }
    }
    let left_out = view.left_out.iter();
    notes.extend(left_out.map(|folder| search_texts::text(language, SearchText::NotInLibrary { folder })));
    for (place, note) in (0_u32..).zip(notes) {
        out.label(FOUND + place, note.clone());
        out.tooltip(FOUND + place, note);
    }
    for (index, label) in [
        (RUN_AGAIN, WorkspaceText::RunAgain),
        (BACK, WorkspaceText::BackToFolder),
    ] {
        let text = out.text(label);
        wide(out, index, text, true);
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    let language = out.language().to_owned();
    out.section(search_texts::text(&language, SearchText::PanelTitle));
    if view.unreadable {
        let text = search_texts::text(&language, SearchText::Unreadable);
        out.label(NOTICE, text.clone());
        out.tooltip(NOTICE, text);
    }
    for row in &view.rows {
        build_row(row, out);
    }
    if let Some(found) = &view.found {
        build_found(found, &language, out);
    }
    let save = search_texts::text(&language, SearchText::SaveCurrent);
    wide(out, SAVE_CURRENT, save, view.can_save);
    match &view.draft {
        Some(draft) => build_draft(draft, out),
        None => wide(out, NEW, search_texts::text(&language, SearchText::NewFilter), true),
    }
}

fn row_action(view: &SearchesView, index: u32) -> Option<SearchAction> {
    view.rows.iter().find_map(|row| {
        let name = || row.name.clone();
        if index == row_index(&row.name, 0) {
            row.runnable.then(|| SearchAction::Show((!row.shown).then(name)))
        } else if index == row_index(&row.name, 1) {
            Some(SearchAction::Rename(name()))
        } else if index == row_index(&row.name, 2) {
            row.runnable.then(|| SearchAction::Edit(name()))
        } else if index == row_index(&row.name, 3) {
            Some(SearchAction::Delete(name()))
        } else {
            None
        }
    })
}

fn draft_action(draft: &DraftView, index: u32) -> Option<SearchAction> {
    Some(match index {
        MATCH => SearchAction::ToggleMatch,
        ADD => SearchAction::ChooseField,
        SAVE => SearchAction::SaveDraft,
        CANCEL => SearchAction::CancelDraft,
        SCOPE => SearchAction::CycleScope,
        SCOPE_ADD => SearchAction::AddScopeFolder,
        index if index >= SCOPE_FOLDER => SearchAction::RemoveScopeFolder(usize::try_from(index - SCOPE_FOLDER).ok()?),
        index if (FIELD..SAVE_CURRENT).contains(&index) => {
            SearchAction::Add(*RuleField::ALL.get(usize::try_from(index - FIELD).ok()?)?)
        }
        index if (RULE..FIELD).contains(&index) => {
            let at = usize::try_from((index - RULE) / PARTS).ok()?;
            if at >= draft.rules.len() {
                return None;
            }
            match (index - RULE) % PARTS {
                OPERATOR => SearchAction::NextOperator(at),
                VALUE => SearchAction::ChangeValue(at),
                REMOVE => SearchAction::Remove(at),
                _ => return None,
            }
        }
        _ => return None,
    })
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    let action = match id.index {
        SAVE_CURRENT => view.can_save.then_some(SearchAction::SaveCurrent),
        NEW => Some(SearchAction::New),
        RUN_AGAIN => Some(SearchAction::RunAgain),
        BACK => Some(SearchAction::LeaveList),
        index if index < NAMED => row_action(view, index),
        index => view.draft.as_ref().and_then(|draft| draft_action(draft, index)),
    }?;
    Some(Action {
        folder_epoch: view.folder_epoch,
        action,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.apply_search_action(action.folder_epoch, &action.action)
}
