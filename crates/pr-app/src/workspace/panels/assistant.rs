//! Rust-only (no C# counterpart): the "Assistant access (MCP)" panel: the on/off switch, what a connected AI app may
//! get and do, the folders it may see and the texts that connect it. At its end, also while access is off and with a
//! damaged settings file, what the assistant changed, with an Undo per entry.

use pr_core::text::untrusted::clean_text;
use pr_core::time::TICKS_PER_SECOND;

use crate::input::primitives::RectD;
use crate::localization::assistant_texts::{self, AssistantText};
use crate::viewmodels::main::{
    AssistantRequest, AssistantView, ChangeSet, LogPlace, LogRow, LogStatus, MainViewModel, Revisions,
};
use crate::workspace::builder::{CHAR_WIDTH, PAD, PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indexes of the folder rows are below this; the fixed ones are above.
const NAMED: u32 = 0x4000_0000;
const INTRO: [u32; 3] = [0x6000_0000, 0x6000_0001, 0x6000_0002];
const TOGGLE: u32 = 0x6000_0003;
const PICTURES: u32 = 0x6000_0004;
const WRITES: u32 = 0x6000_0005;
const ADD: u32 = 0x6000_0006;
const CLAUDE_CODE: u32 = 0x6000_0007;
const CLAUDE_DESKTOP: u32 = 0x6000_0008;
const NONE: [u32; 3] = [0x6000_0009, 0x6000_000A, 0x6000_000B];
const MISSING_EXE: [u32; 3] = [0x6000_000C, 0x6000_000D, 0x6000_000E];
const PROBLEM: [u32; 3] = [0x6000_000F, 0x6000_0010, 0x6000_0011];
const DAMAGED: [u32; 3] = [0x6000_0012, 0x6000_0013, 0x6000_0014];
const RATINGS_OFF: [u32; 3] = [0x6000_0015, 0x6000_0016, 0x6000_0017];
const TEXTS: u32 = 0x6000_0018;
const CHANGES: [u32; 3] = [0x6000_0019, 0x6000_001A, 0x6000_001B];
const CHANGES_PROBLEM: [u32; 3] = [0x6000_001C, 0x6000_001D, 0x6000_001E];
const CLEAR: u32 = 0x6000_001F;

/// The items of one folder, see [`row_index`].
const PATH: u8 = 0;
const REMOVE: u8 = 1;

/// The items of one entry of the changes, see [`entry_index`].
const WHERE: u8 = 0;
const WHAT: u8 = 1;
const STATE: u8 = 2;
const UNDO: u8 = 5;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The panel has a settings store; without one it has no items.
    pub connected: bool,
    /// `None` while nothing was read.
    pub view: Option<AssistantView>,
    /// Ratings are on in the app; without them a connected app cannot change marks or keywords.
    pub ratings: bool,
}

pub type Action = AssistantRequest;

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        connected: vm.assistant_connected(),
        view: vm.assistant_view(),
        ratings: vm.rating_enabled(),
    }
}

pub(crate) fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.assistant_want(visible)
}

/// The item index of a part of the row of `folder`: 0 the path, 1 Remove.
pub fn row_index(folder: &str, part: u8) -> u32 {
    hashed_index(&format!("{part}:{folder}"), NAMED)
}

/// `path` in at most `width` characters: the drive and as much of the end as fits.
fn shortened(path: &str, width: usize) -> String {
    let count = path.chars().count();
    if count <= width {
        return path.to_owned();
    }
    // `X:\`, the ellipsis, the end.
    let head: String = path.chars().take(3).collect();
    let tail: String = path.chars().skip(count - width.saturating_sub(4)).collect();
    format!("{head}\u{2026}{tail}")
}

/// The item index of a part of the entry `id` of the changes: 0 where, 1 what, 2 to 4 its state, 5 Undo.
pub fn entry_index(id: &str, part: u8) -> u32 {
    hashed_index(&format!("change{part}:{id}"), NAMED)
}

/// `text` in at most `width` characters: as much of its start as fits.
fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let head: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{head}\u{2026}")
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Button { text, active: false }, enabled);
}

fn check(out: &mut PanelBuilder<'_>, index: u32, text: String, checked: bool, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Check { text, checked }, enabled);
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if !snapshot.connected {
        return;
    }
    let language = out.language().to_owned();
    let text = |text: AssistantText| assistant_texts::text(&language, text);
    // A closed section is not read, so its header cannot wait for the content.
    out.keep_header(text(AssistantText::Section));
    let Some(view) = &snapshot.view else {
        return;
    };
    // Not negative, and far below `usize::MAX`.
    let width = ((out.area().width - 2.0 * PAD).max(0.0) / CHAR_WIDTH) as usize;
    if view.writable {
        settings_items(snapshot, view, width, out);
    } else {
        out.wrapped_label(DAMAGED, &text(AssistantText::Damaged));
    }
    changes_items(view, width, out);
}

fn settings_items(snapshot: &Snapshot, view: &AssistantView, width: usize, out: &mut PanelBuilder<'_>) {
    let language = out.language().to_owned();
    let text = |text: AssistantText| assistant_texts::text(&language, text);
    let settings = &view.settings;
    let idle = !view.busy;
    let (intro, toggle) = if settings.enabled {
        (AssistantText::IntroOn, AssistantText::TurnOff)
    } else {
        (AssistantText::IntroOff, AssistantText::TurnOn)
    };
    out.wrapped_label(INTRO, &text(intro));
    button(out, TOGGLE, text(toggle), idle);
    let usable = idle && settings.enabled;
    check(
        out,
        PICTURES,
        text(AssistantText::Pictures),
        settings.allow_pictures,
        usable,
    );
    check(out, WRITES, text(AssistantText::Writes), settings.allow_writes, usable);
    check(out, TEXTS, text(AssistantText::Texts), settings.allow_texts, usable);
    if settings.enabled && settings.allow_writes && !snapshot.ratings {
        out.wrapped_label(RATINGS_OFF, &text(AssistantText::RatingsOff));
    }
    // Also while off: a folder can be taken out without first letting a connected app see it.
    for folder in &settings.folders {
        let full = clean_text(folder, usize::MAX);
        let index = row_index(folder, PATH);
        out.label(index, shortened(&full, width));
        out.tooltip(index, full);
        button(out, row_index(folder, REMOVE), text(AssistantText::Remove), idle);
    }
    if settings.enabled {
        if settings.folders.is_empty() {
            out.wrapped_label(NONE, &text(AssistantText::NoFolder));
        }
        button(out, ADD, text(AssistantText::AddFolder), idle);
        if view.server_exe {
            button(out, CLAUDE_CODE, text(AssistantText::CopyClaudeCode), idle);
            button(out, CLAUDE_DESKTOP, text(AssistantText::CopyClaudeDesktop), idle);
        } else {
            out.wrapped_label(MISSING_EXE, &text(AssistantText::MissingExe));
        }
    }
    if let Some(problem) = &view.problem {
        out.wrapped_label(PROBLEM, problem);
    }
}

/// What the assistant changed, newest first; nothing without an entry.
fn changes_items(view: &AssistantView, width: usize, out: &mut PanelBuilder<'_>) {
    let language = out.language().to_owned();
    let text = |text: AssistantText| assistant_texts::text(&language, text);
    if view.changes.is_empty() && view.changes_problem.is_none() {
        return;
    }
    out.wrapped_label(CHANGES, &text(AssistantText::ChangesHeading));
    if let Some(problem) = &view.changes_problem {
        out.wrapped_label(CHANGES_PROBLEM, problem);
    }
    for row in view.changes.iter() {
        entry_items(row, !view.changes_busy, width, &language, out);
    }
    if view.clearable {
        button(out, CLEAR, text(AssistantText::ClearList), !view.changes_busy);
    }
}

fn entry_items(row: &LogRow, idle: bool, width: usize, language: &str, out: &mut PanelBuilder<'_>) {
    let text = |text: AssistantText| assistant_texts::text(language, text);
    let lines =
        |part: u8| [part, part.saturating_add(1), part.saturating_add(2)].map(|part| entry_index(&row.id, part));
    let Some(summary) = &row.what else {
        out.wrapped_label(lines(STATE), &text(AssistantText::EntryUnreadable));
        return;
    };
    let (year, month, day) = summary.time.date();
    let seconds = summary.time.ticks().rem_euclid(86_400 * TICKS_PER_SECOND) / TICKS_PER_SECOND;
    let time = format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60
    );
    let place = assistant_texts::place(language, &summary.place);
    let room = width.saturating_sub(time.chars().count() + 3);
    let short = match &summary.place {
        LogPlace::Folder(_) => shortened(&place, room),
        LogPlace::SeveralFolders | LogPlace::Collection(_) => cut(&place, room),
    };
    let head = entry_index(&row.id, WHERE);
    out.label(head, cut(&format!("{time} \u{b7} {short}"), width));
    out.tooltip(head, format!("{time} \u{b7} {place}"));
    let detail = assistant_texts::change_detail(language, &summary.detail);
    let what = entry_index(&row.id, WHAT);
    out.label(what, cut(&detail, width));
    out.tooltip(what, detail);
    let undo = match summary.status {
        LogStatus::Undoable => true,
        LogStatus::Undone => {
            out.wrapped_label(lines(STATE), &text(AssistantText::Undone));
            false
        }
        LogStatus::Unknown { undoable } => {
            out.wrapped_label(lines(STATE), &text(AssistantText::ResultUnknown));
            undoable
        }
        LogStatus::Nothing => false,
    };
    if undo {
        button(out, entry_index(&row.id, UNDO), text(AssistantText::Undo), idle);
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    let settings = &view.settings;
    match id.index {
        TOGGLE if settings.enabled => Some(AssistantRequest::TurnOff),
        TOGGLE => Some(AssistantRequest::TurnOn),
        PICTURES => Some(AssistantRequest::Pictures(!settings.allow_pictures)),
        WRITES => Some(AssistantRequest::Writes(!settings.allow_writes)),
        TEXTS => Some(AssistantRequest::Texts(!settings.allow_texts)),
        ADD => Some(AssistantRequest::AddFolder),
        CLAUDE_CODE => Some(AssistantRequest::CopyClaudeCode),
        CLAUDE_DESKTOP => Some(AssistantRequest::CopyClaudeDesktop),
        CLEAR => Some(AssistantRequest::ClearList),
        index => settings
            .folders
            .iter()
            .find(|folder| row_index(folder, REMOVE) == index)
            .map(|folder| AssistantRequest::RemoveFolder(folder.clone()))
            .or_else(|| {
                view.changes
                    .iter()
                    .find(|row| entry_index(&row.id, UNDO) == index)
                    .map(|row| AssistantRequest::Undo(row.id.clone()))
            }),
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.assistant_request(action)
}
