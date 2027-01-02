//! Rust-only (no C# counterpart): how a panel adds its items (ADR-D-2026-12-24, plan section 1.5, step W6). Each panel
//! gets one builder that stacks rows from the top of its place; [`PanelUi`] keeps what the user did to the panels:
//! the collapsed sections, which the view model stores, and the scrolling with its glide, for this window only.

use std::collections::HashSet;

use pr_core::settings::workspace_settings::ClosedSections;

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::overlay::animator::ease;
use crate::overlay::contracts::Easing;

use super::interact::WHEEL_SCROLL_DIP;
use super::layout::{WorkspaceModule, WorkspaceView};
use super::panels::{self, PanelKind};
use super::scene::{GroupId, ItemKind, SceneItem, WidgetId};

/// Height of a text row, DIP.
pub const ROW: f64 = 22.0;
/// Height of a section header.
pub const HEADER: f64 = 24.0;
/// Space left of, right of and below the rows of a section.
pub const PAD: f64 = 8.0;
/// Space between two rows.
pub const GAP: f64 = 4.0;
/// Height of a line of a wrapped text; no space lies between the lines of one text.
pub const LINE: f64 = 16.0;
/// Height of the row of the bar of a running task.
pub const BAR: f64 = 8.0;
/// Width of a character of the panel font, DIP: an estimate, as no font is measured while a panel is built.
pub const CHAR_WIDTH: f64 = 6.0;
/// The item indexes a [`whole_label`](PanelBuilder::whole_label) takes, one for each of its lines.
pub const WHOLE_LINES: u32 = 256;
/// The item index of a section header; a click on it collapses the section.
pub const HEADER_INDEX: u32 = u32::MAX;

/// How long a side column takes to reach the goal of the wheel.
pub const GLIDE_MS: f64 = 120.0;
/// A wheel notch moves a side column this many times as far as the other scroll groups.
const COLUMN_WHEEL_FACTOR: f64 = 2.0;
/// The scroll mark of a column: its width, its distance from the right edge and its least length.
const MARK_WIDTH: f64 = 3.0;
const MARK_INSET: f64 = 2.0;
const MARK_MIN_LENGTH: f64 = 24.0;

/// An item index made from what the item does, below `limit` (a power of two). For rows that come and go: a press on one
/// is never released as the one that took its place.
pub fn hashed_index(key: &str, limit: u32) -> u32 {
    const OFFSET: u32 = 0x811C_9DC5;
    const PRIME: u32 = 0x0100_0193;
    // FNV-1a: the multiplication wraps by definition of the hash.
    let hash = key
        .bytes()
        .fold(OFFSET, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(PRIME));
    hash & (limit - 1)
}

/// Breaks `text` between words into at most `most` lines of `width` characters; the last one takes the rest.
fn wrap(text: &str, width: usize, most: usize) -> Vec<String> {
    if text.chars().count() <= width {
        return vec![text.to_owned()];
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let longer = line.chars().count() + 1 + word.chars().count();
        if !line.is_empty() && longer > width && lines.len() + 1 < most {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    lines.push(line);
    lines
}

/// The scroll groups.
pub const GROUP_LEFT: GroupId = GroupId(1);
pub const GROUP_RIGHT: GroupId = GroupId(2);
pub const GROUP_FILM: GroupId = GroupId(3);
pub const GROUP_GRID: GroupId = GroupId(4);
/// The crop frame, clipped to the image area; it does not scroll.
pub const GROUP_CROP: GroupId = GroupId(5);
const GROUPS: usize = 5;

/// A row the column scrolls into view, once for each new `key`.
#[derive(Debug, Clone, PartialEq)]
pub struct Reveal {
    pub key: String,
    /// From the top of the panel.
    pub top: f64,
    pub height: f64,
}

/// What one panel built.
#[derive(Debug, Default)]
pub struct Built {
    pub items: Vec<SceneItem>,
    /// Hover texts of some items.
    pub tips: Vec<(WidgetId, String)>,
    /// Items that take a double click to type their value.
    pub entries: Vec<WidgetId>,
    /// What the panel takes of its column; 0 without items.
    pub height: f64,
    /// The size of all content of a panel that scrolls itself (filmstrip: width, grid: height).
    pub extent: Option<f64>,
    /// `None` when nothing has to be in view, or the section is collapsed.
    pub reveal: Option<Reveal>,
}

/// Collects the items of one panel.
#[derive(Debug)]
pub struct PanelBuilder<'a> {
    owner: u16,
    area: RectD,
    y: f64,
    title: Option<String>,
    header: bool,
    items: Vec<SceneItem>,
    tips: Vec<(WidgetId, String)>,
    entries: Vec<WidgetId>,
    extent: Option<f64>,
    reveal: Option<Reveal>,
    language: &'a str,
}

impl<'a> PanelBuilder<'a> {
    /// `area`: the place of the panel. In a column, `area.y` is where this panel starts.
    pub fn new(owner: u16, area: RectD, language: &'a str) -> Self {
        Self {
            owner,
            area,
            y: area.y,
            title: None,
            header: false,
            items: Vec::new(),
            tips: Vec::new(),
            entries: Vec::new(),
            extent: None,
            reveal: None,
            language,
        }
    }

    pub fn area(&self) -> RectD {
        self.area
    }

    pub fn language(&self) -> &str {
        self.language
    }

    pub fn text(&self, text: WorkspaceText) -> String {
        workspace_texts::text_for(self.language, text)
    }

    /// Names the section. The header appears with the first row, so a panel without content shows nothing.
    pub fn section(&mut self, title: String) {
        self.title = Some(title);
    }

    /// Names the section and adds its header now, rows or not: [`finish`](Self::finish) keeps it for a closed section.
    pub(super) fn keep_header(&mut self, title: String) {
        self.section(title);
        self.open_header();
    }

    fn open_header(&mut self) {
        if self.header {
            return;
        }
        let Some(title) = self.title.clone() else {
            return;
        };
        self.header = true;
        let rect = RectD {
            x: self.area.x,
            y: self.y,
            width: self.area.width,
            height: HEADER,
        };
        self.push(
            HEADER_INDEX,
            rect,
            ItemKind::Header {
                text: title,
                open: true,
            },
            true,
        );
        self.tooltip(HEADER_INDEX, panels::header_tip(self.language).to_owned());
        self.y += HEADER + GAP;
    }

    /// The next full-width row (inside the padding).
    pub fn row(&mut self, height: f64) -> RectD {
        let rect = self.place(height);
        self.y += GAP;
        rect
    }

    /// As [`row`](Self::row), with no space after it.
    fn place(&mut self, height: f64) -> RectD {
        self.open_header();
        let rect = RectD {
            x: self.area.x + PAD,
            y: self.y,
            width: (self.area.width - 2.0 * PAD).max(0.0),
            height,
        };
        self.y += height;
        rect
    }

    /// Adds an item at a rectangle of the panel's place.
    pub fn push(&mut self, index: u32, rect: RectD, kind: ItemKind, enabled: bool) {
        self.items.push(SceneItem {
            id: WidgetId {
                owner: self.owner,
                index,
            },
            rect,
            kind,
            enabled,
        });
    }

    /// A row of text.
    pub fn label(&mut self, index: u32, text: String) {
        let rect = self.row(ROW);
        self.push(index, rect, ItemKind::Label { text }, true);
    }

    /// A text of up to three lines, broken between words: one of `indices` per line, each with the whole text on hover.
    pub fn wrapped_label(&mut self, indices: [u32; 3], text: &str) {
        self.lines_label(indices.into_iter(), 3, text);
    }

    /// As [`wrapped_label`](Self::wrapped_label), with as many lines as the text needs: the indexes from `first`, up to
    /// [`WHOLE_LINES`] of them.
    pub fn whole_label(&mut self, first: u32, text: &str) {
        self.lines_label(first..first.saturating_add(WHOLE_LINES), WHOLE_LINES as usize, text);
    }

    fn lines_label(&mut self, indices: impl Iterator<Item = u32>, most: usize, text: &str) {
        // Not negative, and far below `usize::MAX`.
        let width = ((self.area.width - 2.0 * PAD).max(0.0) / CHAR_WIDTH) as usize;
        for (index, line) in indices.zip(wrap(text, width, most)) {
            let rect = self.place(LINE);
            self.push(index, rect, ItemKind::Label { text: line }, true);
            self.tooltip(index, text.to_owned());
        }
        self.y += GAP;
    }

    /// As [`wrapped_label`](Self::wrapped_label), but takes the room of three lines also for a shorter text or none:
    /// what follows stays put when the text comes, changes or goes.
    pub fn reserved_label(&mut self, indices: [u32; 3], text: Option<&str>) {
        // Before the end is measured: the first row of a panel brings the header.
        self.open_header();
        let end = self.y + 3.0 * LINE + GAP;
        if let Some(text) = text {
            self.wrapped_label(indices, text);
        }
        self.y = end;
    }

    /// As [`reserved_label`](Self::reserved_label), with the bar of a task of unknown length above the text, in the same
    /// room: a text of up to two lines fits.
    pub fn reserved_progress(&mut self, bar: u32, indices: [u32; 3], text: &str) {
        self.open_header();
        let end = self.y + 3.0 * LINE + GAP;
        let area = self.row(BAR);
        self.push(bar, area, ItemKind::Progress { fraction: None }, true);
        self.wrapped_label(indices, text);
        self.y = end.max(self.y);
    }

    pub fn tooltip(&mut self, index: u32, text: String) {
        self.tips.push((
            WidgetId {
                owner: self.owner,
                index,
            },
            text,
        ));
    }

    /// A double click on the item `index` opens a box to type its value.
    pub fn entry(&mut self, index: u32) {
        self.entries.push(WidgetId {
            owner: self.owner,
            index,
        });
    }

    /// Asks the column to bring `rect` (a row of this panel) into view when `key` is new.
    pub fn reveal(&mut self, rect: RectD, key: String) {
        self.reveal = Some(Reveal {
            key,
            top: rect.y - self.area.y,
            height: rect.height,
        });
    }

    /// The size of all content of a panel that scrolls itself.
    pub fn set_extent(&mut self, content: f64) {
        self.extent = Some(content);
    }

    /// Ends the panel; `collapsed` keeps only its header.
    pub fn finish(mut self, collapsed: bool) -> Built {
        let has_content = self.items.iter().any(|item| item.id.index != HEADER_INDEX);
        if !has_content && !(collapsed && self.header) {
            return Built {
                extent: self.extent,
                ..Built::default()
            };
        }
        let mut height = self.y - self.area.y + if self.header { PAD - GAP } else { 0.0 };
        if collapsed && self.header {
            self.items.retain(|item| item.id.index == HEADER_INDEX);
            if let Some(ItemKind::Header { open, .. }) = self.items.first_mut().map(|item| &mut item.kind) {
                *open = false;
            }
            self.tips.retain(|(id, _)| id.index == HEADER_INDEX);
            self.entries.clear();
            self.reveal = None;
            height = HEADER + GAP;
        }
        Built {
            items: self.items,
            tips: self.tips,
            entries: self.entries,
            height,
            extent: self.extent,
            reveal: self.reveal,
        }
    }
}

/// A side column on its way to the goal of the wheel.
#[derive(Debug, Clone, Copy)]
struct Glide {
    from: f64,
    to: f64,
    start_ms: f64,
}

/// What the user did to the panels. The default has every section open.
#[derive(Debug, Default)]
pub struct PanelUi {
    collapsed: HashSet<PanelKind>,
    /// The offset the user asked for. Content that shrinks for a moment (the details of a photo still loading) shows
    /// less of it and does not forget it.
    scroll: [f64; GROUPS],
    /// Largest scroll offset of each group, from the last layout.
    limit: [f64; GROUPS],
    /// The offset the pointer works at, 0 for none: content that shrinks under it does not move the group.
    held: [f64; GROUPS],
    /// The height of each group's window in the last layout.
    view: [f64; GROUPS],
    /// Module, view and edit photo of the last layout.
    context: Option<(WorkspaceModule, WorkspaceView, Option<String>)>,
    /// The key of the row each group last brought into view.
    revealed: [Option<String>; GROUPS],
    /// The section the right column is to show, and whether also when it is in sight already.
    wish: Option<(PanelKind, bool)>,
    /// The offsets asked of the left and right column in the module that is not on screen.
    parked: [f64; 2],
    /// Only the two side columns ever have one.
    glides: [Option<Glide>; GROUPS],
    /// Set while CPU and RAM are saved: nothing glides.
    still: bool,
    version: u64,
}

fn slot(group: GroupId) -> Option<usize> {
    usize::from(group.0).checked_sub(1).filter(|index| *index < GROUPS)
}

impl PanelUi {
    /// Opens or closes a section.
    pub fn toggle(&mut self, kind: PanelKind) {
        if !self.collapsed.remove(&kind) {
            self.collapsed.insert(kind);
        }
        self.held = [0.0; GROUPS];
        self.glides = [None; GROUPS];
        self.wish = None;
        self.version = self.version.wrapping_add(1);
    }

    /// Closes exactly the sections of `set`.
    pub fn set_closed(&mut self, set: ClosedSections) {
        self.collapsed = panels::ALL
            .iter()
            .copied()
            .filter(|kind| kind.section_name().is_some_and(|name| set.contains(name)))
            .collect();
        self.held = [0.0; GROUPS];
        self.glides = [None; GROUPS];
        self.wish = None;
        self.version = self.version.wrapping_add(1);
    }

    /// The closed sections, as they are stored.
    pub fn closed(&self) -> ClosedSections {
        ClosedSections::from_names(self.collapsed.iter().filter_map(|kind| kind.section_name()))
    }

    /// Opens the section of `kind` and closes the others of its column, also those of the other module.
    pub fn only(&mut self, kind: PanelKind) {
        let column = kind.slot();
        for &other in panels::ALL {
            if other == kind {
                self.collapsed.remove(&other);
            } else if other.slot() == column && other.section_name().is_some() {
                self.collapsed.insert(other);
            }
        }
        self.held = [0.0; GROUPS];
        self.glides = [None; GROUPS];
        self.wish = None;
        self.version = self.version.wrapping_add(1);
    }

    /// Opens the section of `kind` and asks the right column to scroll to its top, at the first layout that has it.
    /// Without `force` the column stays when that top is in the upper half of the view already.
    pub fn show_section(&mut self, kind: PanelKind, force: bool) {
        if self.collapsed.remove(&kind) {
            self.held = [0.0; GROUPS];
        }
        self.glides = [None; GROUPS];
        self.wish = Some((kind, force));
        self.version = self.version.wrapping_add(1);
    }

    pub(super) fn wished(&self) -> Option<PanelKind> {
        self.wish.map(|(kind, _)| kind)
    }

    /// The wished section starts at `top` of the content. The row of `key` counts as brought into view, so that it does
    /// not take the column away again. The offset asked for may lie past the content: content that grows is followed.
    pub(super) fn grant_wish(&mut self, group: GroupId, top: f64, content: f64, view: f64, key: Option<&str>) {
        let Some(index) = slot(group).filter(|_| view > 0.0) else {
            return;
        };
        let Some((_, force)) = self.wish.take() else {
            return;
        };
        if let Some(key) = key {
            self.revealed[index] = Some(key.to_owned());
        }
        self.glides[index] = None;
        let offset = self.scroll[index].min((content - view).max(self.held[index]).max(0.0));
        if force || top < offset || top > offset + view / 2.0 {
            self.scroll[index] = top;
            self.held[index] = 0.0;
        }
    }

    pub fn is_collapsed(&self, kind: PanelKind) -> bool {
        self.collapsed.contains(&kind)
    }

    /// The panels of `visible` whose content is on screen: the workers of a closed section have nothing to do.
    pub fn open_panels(&self, visible: &[PanelKind]) -> Vec<PanelKind> {
        visible
            .iter()
            .copied()
            .filter(|kind| !self.is_collapsed(*kind))
            .collect()
    }

    /// The offset on screen: the asked one, within the content of the last layout.
    pub fn scroll(&self, group: GroupId) -> f64 {
        slot(group).map_or(0.0, |index| self.scroll[index].min(self.limit[index]))
    }

    /// Scrolls within the last known content; true when the offset moved.
    pub fn scroll_by(&mut self, group: GroupId, delta: f64) -> bool {
        let Some(index) = slot(group) else {
            return false;
        };
        // The user has the column now.
        if group == GROUP_RIGHT {
            self.wish = None;
        }
        self.glides[index] = None;
        let current = self.scroll(group);
        let next = (current + delta).clamp(0.0, self.limit[index]);
        if !next.is_finite() || next == current {
            return false;
        }
        self.move_to(index, next);
        true
    }

    /// Puts the group at `next`, which lies within its content; a held offset follows.
    fn move_to(&mut self, index: usize, next: f64) {
        if next == self.scroll[index] {
            return;
        }
        self.scroll[index] = next;
        if self.held[index] > 0.0 {
            self.held[index] = next;
        }
        self.version = self.version.wrapping_add(1);
    }

    /// The wheel over a group; `delta` is that of [`Outcome::Scroll`](super::interact::Outcome::Scroll). A whole notch
    /// over a side column goes twice as far and glides there from where the column is; further notches add to the goal.
    /// Anything else (a touchpad, another group) and everything while CPU is saved moves at once. True when the column
    /// moved or a glide began or was given up.
    pub fn glide_by(&mut self, group: GroupId, delta: f64, now_ms: f64) -> bool {
        let notches = delta / WHEEL_SCROLL_DIP;
        let column = group == GROUP_LEFT || group == GROUP_RIGHT;
        let Some(index) = slot(group).filter(|_| column && notches != 0.0 && notches.fract() == 0.0) else {
            return self.scroll_by(group, delta);
        };
        let delta = delta * COLUMN_WHEEL_FACTOR;
        if self.still {
            return self.scroll_by(group, delta);
        }
        if group == GROUP_RIGHT {
            self.wish = None;
        }
        let current = self.scroll(group);
        let running = self.glides[index].take();
        // Turning back starts from where the column is.
        let goal = running
            .filter(|glide| (glide.to - current) * delta > 0.0)
            .map_or(current, |glide| glide.to);
        let to = (goal + delta).clamp(0.0, self.limit[index]);
        if !to.is_finite() || to == current {
            return running.is_some();
        }
        self.glides[index] = Some(Glide {
            from: current,
            to,
            start_ms: now_ms,
        });
        true
    }

    /// Moves the gliding columns to where they are at `now_ms`; true while one is still moving.
    pub fn advance(&mut self, now_ms: f64) -> bool {
        let mut moving = false;
        for index in 0..GROUPS {
            let Some(glide) = self.glides[index] else {
                continue;
            };
            let t = ((now_ms - glide.start_ms) / GLIDE_MS).clamp(0.0, 1.0);
            let next = if t < 1.0 {
                moving = true;
                glide.from + (glide.to - glide.from) * ease(Easing::QuadraticOut, t)
            } else {
                self.glides[index] = None;
                glide.to
            };
            self.move_to(index, next.clamp(0.0, self.limit[index]));
        }
        moving
    }

    pub fn is_gliding(&self, group: GroupId) -> bool {
        slot(group).is_some_and(|index| self.glides[index].is_some())
    }

    /// Ends every glide where it is.
    pub fn stop_glides(&mut self) {
        self.glides = [None; GROUPS];
    }

    /// Puts every gliding column at its goal; true when one moved.
    pub fn finish_glides(&mut self) -> bool {
        let before = self.version;
        for index in 0..GROUPS {
            if let Some(glide) = self.glides[index].take() {
                self.move_to(index, glide.to.clamp(0.0, self.limit[index]));
            }
        }
        self.version != before
    }

    /// Sets whether CPU and RAM are saved; a running glide then ends at its goal.
    pub fn set_still(&mut self, still: bool) {
        self.still = still;
        if still {
            self.finish_glides();
        }
    }

    /// The scroll mark of a column whose scrolled window is `view`; `None` when all of its content fits.
    pub fn mark(&self, group: GroupId, view: RectD) -> Option<RectD> {
        let limit = self.limit[slot(group)?];
        if limit <= 0.0 || view.height <= 0.0 {
            return None;
        }
        let length = (view.height / (limit + view.height) * view.height)
            .max(MARK_MIN_LENGTH)
            .min(view.height);
        Some(RectD {
            x: view.right() - MARK_INSET - MARK_WIDTH,
            y: view.y + (view.height - length) * (self.scroll(group) / limit),
            width: MARK_WIDTH,
            height: length,
        })
    }

    /// Call before a layout. Another module, view or photo has other content, so no offset is held for it. Each module
    /// has its own offsets of the two columns.
    pub fn follow_context(&mut self, module: WorkspaceModule, view: WorkspaceView, photo: Option<&str>) {
        let same = self
            .context
            .as_ref()
            .is_some_and(|(m, v, p)| *m == module && *v == view && p.as_deref() == photo);
        if !same {
            // The first layout has no context to change from.
            if let Some((old, ..)) = &self.context {
                self.wish = None;
                if *old != module {
                    // The groups of the columns are the first two.
                    for (offset, parked) in self.scroll.iter_mut().zip(&mut self.parked) {
                        std::mem::swap(offset, parked);
                    }
                }
            }
            self.held = [0.0; GROUPS];
            self.glides = [None; GROUPS];
            self.context = Some((module, view, photo.map(str::to_owned)));
        }
    }

    /// Keeps the offset on screen until the group is scrolled or its window changes height, a section opens or closes,
    /// another row is brought into view or [`follow_context`](Self::follow_context) sees a change: a click that
    /// shortens the content must leave what is under the pointer where it is.
    pub fn hold_scroll(&mut self, group: GroupId) {
        if let Some(index) = slot(group) {
            self.held[index] = self.scroll(group);
        }
    }

    /// Forgets the part of the asked offset that lies past the content. Call when the user presses or drags something:
    /// content that grows under the pointer must not move the group.
    pub fn settle_scroll(&mut self, group: GroupId) {
        let shown = self.scroll(group);
        if let Some(index) = slot(group) {
            self.scroll[index] = shown;
            self.glides[index] = None;
        }
    }

    /// Brings content into view: `offset` turns the offset on screen into the wanted one. For content that was not
    /// laid out yet, `content` and `view` give the limit.
    pub fn scroll_to(&mut self, group: GroupId, content: f64, view: f64, offset: impl FnOnce(f64) -> f64) {
        let current = self.set_extent(group, content, view);
        let next = offset(current);
        self.scroll_by(group, next - current);
    }

    /// Scrolls so that the row at `top` of the content is in the window, only when `key` differs from the last one:
    /// afterwards the user scrolls freely. Call before [`set_extent`](Self::set_extent).
    pub fn reveal(&mut self, group: GroupId, row: &Reveal, top: f64, content: f64, view: f64) {
        let Some(index) = slot(group) else {
            return;
        };
        if view <= 0.0 || self.revealed[index].as_deref() == Some(row.key.as_str()) {
            return;
        }
        self.revealed[index] = Some(row.key.clone());
        self.held[index] = 0.0;
        self.glides[index] = None;
        let limit = (content - view).max(0.0);
        let offset = self.scroll[index].min(limit);
        if top < offset || top + row.height > offset + view {
            // In the middle of the window, so that its neighbours show too.
            self.scroll[index] = (top - (view - row.height) / 2.0).clamp(0.0, limit);
        }
    }

    /// Counts the row of `key` as brought into view, so the column stays where it is.
    pub fn keep_scroll(&mut self, group: GroupId, key: String) {
        if let Some(index) = slot(group) {
            self.revealed[index] = Some(key);
        }
    }

    /// Records the size of the content and of its window. Returns the offset on screen, clamped to them.
    pub fn set_extent(&mut self, group: GroupId, content: f64, view: f64) -> f64 {
        let Some(index) = slot(group) else {
            return 0.0;
        };
        if view != self.view[index] {
            self.held[index] = 0.0;
            self.view[index] = view;
        }
        let limit = content - view;
        let limit = if limit.is_finite() { limit.max(0.0) } else { 0.0 }.max(self.held[index]);
        self.limit[index] = limit;
        // Content that got shorter pulls the goal in. A column already at or past the new end stops there.
        if let Some(glide) = self.glides[index].filter(|glide| glide.to > limit) {
            let shown = self.scroll[index];
            self.glides[index] = (shown < limit).then_some(Glide {
                from: shown,
                to: limit,
                ..glide
            });
        }
        self.scroll(group)
    }

    /// Changes with every [`toggle`](Self::toggle) and scroll, each step of a glide included.
    pub fn version(&self) -> u64 {
        self.version
    }
}
