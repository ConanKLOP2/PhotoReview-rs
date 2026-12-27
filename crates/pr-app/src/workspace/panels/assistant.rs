//! Rust-only (no C# counterpart): the "Assistant access (MCP)" panel: the on/off switch, what a connected AI app may
//! get and do, the folders it may see and the texts that connect it. A damaged settings file shows only that.

use pr_core::text::untrusted::clean_text;

use crate::input::primitives::RectD;
use crate::localization::assistant_texts::{self, AssistantText};
use crate::viewmodels::main::{AssistantRequest, AssistantView, ChangeSet, MainViewModel, Revisions};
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

/// The items of one folder, see [`row_index`].
const PATH: u8 = 0;
const REMOVE: u8 = 1;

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
    if !view.writable {
        out.wrapped_label(DAMAGED, &text(AssistantText::Damaged));
        return;
    }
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
    // Not negative, and far below `usize::MAX`.
    let width = ((out.area().width - 2.0 * PAD).max(0.0) / CHAR_WIDTH) as usize;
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

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let settings = &snapshot.view.as_ref()?.settings;
    match id.index {
        TOGGLE if settings.enabled => Some(AssistantRequest::TurnOff),
        TOGGLE => Some(AssistantRequest::TurnOn),
        PICTURES => Some(AssistantRequest::Pictures(!settings.allow_pictures)),
        WRITES => Some(AssistantRequest::Writes(!settings.allow_writes)),
        TEXTS => Some(AssistantRequest::Texts(!settings.allow_texts)),
        ADD => Some(AssistantRequest::AddFolder),
        CLAUDE_CODE => Some(AssistantRequest::CopyClaudeCode),
        CLAUDE_DESKTOP => Some(AssistantRequest::CopyClaudeDesktop),
        index => settings
            .folders
            .iter()
            .find(|folder| row_index(folder, REMOVE) == index)
            .map(|folder| AssistantRequest::RemoveFolder(folder.clone())),
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.assistant_request(action)
}
