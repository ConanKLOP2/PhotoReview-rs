//! Rust-only (no C# counterpart): how a panel adds its items (ADR-D-2026-12-24, plan section 1.5, step W6). Each panel
//! gets one builder that stacks rows from the top of its place; [`PanelUi`] keeps what the user did to the panels
//! (collapsed sections, scrolling) for this window only.

use std::collections::HashSet;

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::{self, WorkspaceText};

use super::panels::PanelKind;
use super::scene::{GroupId, ItemKind, SceneItem, WidgetId};

/// Height of a text row, DIP.
pub const ROW: f64 = 22.0;
/// Height of a section header.
pub const HEADER: f64 = 24.0;
/// Space left of, right of and below the rows of a section.
pub const PAD: f64 = 8.0;
/// Space between two rows.
pub const GAP: f64 = 4.0;
/// The item index of a section header; a click on it collapses the section.
pub const HEADER_INDEX: u32 = u32::MAX;

/// The scroll groups.
pub const GROUP_LEFT: GroupId = GroupId(1);
pub const GROUP_RIGHT: GroupId = GroupId(2);
pub const GROUP_FILM: GroupId = GroupId(3);
pub const GROUP_GRID: GroupId = GroupId(4);
const GROUPS: usize = 4;

/// What one panel built.
#[derive(Debug, Default)]
pub struct Built {
    pub items: Vec<SceneItem>,
    /// Hover texts of some items.
    pub tips: Vec<(WidgetId, String)>,
    /// What the panel takes of its column; 0 without items.
    pub height: f64,
    /// The size of all content of a panel that scrolls itself (filmstrip: width, grid: height).
    pub extent: Option<f64>,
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
    extent: Option<f64>,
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
            extent: None,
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
        self.y += HEADER + GAP;
    }

    /// The next full-width row (inside the padding).
    pub fn row(&mut self, height: f64) -> RectD {
        self.open_header();
        let rect = RectD {
            x: self.area.x + PAD,
            y: self.y,
            width: (self.area.width - 2.0 * PAD).max(0.0),
            height,
        };
        self.y += height + GAP;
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

    pub fn tooltip(&mut self, index: u32, text: String) {
        self.tips.push((
            WidgetId {
                owner: self.owner,
                index,
            },
            text,
        ));
    }

    /// The size of all content of a panel that scrolls itself.
    pub fn set_extent(&mut self, content: f64) {
        self.extent = Some(content);
    }

    /// Ends the panel; `collapsed` keeps only its header.
    pub fn finish(mut self, collapsed: bool) -> Built {
        let has_content = self.items.iter().any(|item| item.id.index != HEADER_INDEX);
        if !has_content {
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
            self.tips.clear();
            height = HEADER + GAP;
        }
        Built {
            items: self.items,
            tips: self.tips,
            height,
            extent: self.extent,
        }
    }
}

/// What the user did to the panels. Not stored: a new window starts with every section open.
#[derive(Debug, Default)]
pub struct PanelUi {
    collapsed: HashSet<PanelKind>,
    /// The offset the user asked for. Content that shrinks for a moment (the details of a photo still loading) shows
    /// less of it and does not forget it.
    scroll: [f64; GROUPS],
    /// Largest scroll offset of each group, from the last layout.
    limit: [f64; GROUPS],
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
        self.version = self.version.wrapping_add(1);
    }

    pub fn is_collapsed(&self, kind: PanelKind) -> bool {
        self.collapsed.contains(&kind)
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
        let current = self.scroll(group);
        let next = (current + delta).clamp(0.0, self.limit[index]);
        if !next.is_finite() || next == current {
            return false;
        }
        self.scroll[index] = next;
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Brings content into view: `offset` turns the offset on screen into the wanted one. For content that was not
    /// laid out yet, `content` and `view` give the limit.
    pub fn reveal(&mut self, group: GroupId, content: f64, view: f64, offset: impl FnOnce(f64) -> f64) {
        let current = self.set_extent(group, content, view);
        let next = offset(current);
        self.scroll_by(group, next - current);
    }

    /// Records the size of the content and of its window. Returns the offset on screen, clamped to them.
    pub fn set_extent(&mut self, group: GroupId, content: f64, view: f64) -> f64 {
        let Some(index) = slot(group) else {
            return 0.0;
        };
        let limit = content - view;
        self.limit[index] = if limit.is_finite() { limit.max(0.0) } else { 0.0 };
        self.scroll(group)
    }

    /// Changes with every [`toggle`](Self::toggle) and scroll.
    pub fn version(&self) -> u64 {
        self.version
    }
}
