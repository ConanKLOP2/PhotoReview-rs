//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the selection of the workspace layout.
//!
//! The set itself is [`PhotoSelection`](crate::viewmodels::selection::PhotoSelection). It is live only in the Library
//! Grid and Loupe: Develop, Compare and Survey keep it and do not use it; Classic never has one. While it is live, a
//! command for one photo acts on all of it (`batch`, `batch_rating`, `batch_collection`, `batch_export`) or is refused.

use pr_core::catalog::types::is_video_path;
use pr_core::metadata::XmpChange;
use pr_core::text::eq_ignore_case;

use super::state::{ChangeSet, MainProperty, MainViewModel};
use super::workspace::workspace_change;
use crate::input::shortcut_router::WorkspaceKeys;
use crate::localization::video_texts;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::edit::EditAction;
use crate::viewmodels::selection::{ListStamp, SelectOp};

/// A selecting click on a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectKind {
    /// Ctrl+click.
    Toggle,
    /// Shift+click.
    Range,
}

/// A command for one photo; while photos are selected it has a batch path or is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PhotoCommand {
    File,
    Metadata(XmpChange),
    Collection { name: String },
    Edit(EditAction),
    Export,
    ExternalEditor,
}

/// The pictures of `paths` in their order, and how many videos were left out.
pub(super) fn pictures_only(paths: Vec<String>) -> (Vec<String>, usize) {
    let all = paths.len();
    let pictures: Vec<String> = paths.into_iter().filter(|path| !is_video_path(path)).collect();
    let skipped = all - pictures.len();
    (pictures, skipped)
}

impl MainViewModel {
    /// The file on screen is a video: the commands for pictures do not act on it.
    pub(crate) fn current_is_video(&self) -> bool {
        self.current_file_path().is_some_and(|path| is_video_path(&path))
    }

    /// A command for one picture was given on a video.
    pub(super) fn refuse_video(&mut self) -> ChangeSet {
        let text = video_texts::this_is_a_video(&self.language());
        self.set_failure_status(&text)
    }

    /// A batch had nothing but videos.
    pub(super) fn show_videos_skipped(&mut self, videos: usize) -> ChangeSet {
        let text = video_texts::videos_skipped(&self.language(), videos);
        self.set_status_text(&text)
    }

    /// Ctrl+click or Shift+click on a grid or filmstrip cell; `path` and `folder_epoch` are those of the cell. Nothing
    /// happens outside the Library Grid and Loupe, for another folder load or a photo that left, or while a folder load,
    /// keys or the Explorer order are pending; a range also waits for a pending filter or sort.
    pub fn select_photo(&mut self, path: &str, folder_epoch: i64, kind: SelectKind) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || !self.can_select() {
            return ChangeSet::default();
        }
        if kind == SelectKind::Range && self.is_library_view_pending() {
            return ChangeSet::default();
        }
        let Ok(index) = usize::try_from(self.catalog.index_of(path)) else {
            return ChangeSet::default();
        };
        self.apply_selection(match kind {
            SelectKind::Toggle => SelectOp::Toggle(index),
            SelectKind::Range => SelectOp::Range(index),
        })
    }

    /// Ctrl+A: every photo of the shown list.
    pub fn select_all_shown(&mut self) -> ChangeSet {
        if !self.can_select() || self.is_library_view_pending() {
            return ChangeSet::default();
        }
        self.apply_selection(SelectOp::All)
    }

    /// The selected photos in shown order; empty means the one photo on screen, as without a selection.
    pub fn selected_photos(&self) -> Vec<String> {
        self.live_selection()
            .map(|stamp| self.selection.ordered(&self.catalog.paths(), stamp))
            .unwrap_or_default()
    }

    /// The selected photos also where the selection is only kept (Develop, Compare, Survey): to select them again after
    /// the list changed by itself.
    pub(super) fn held_selection(&self) -> Vec<String> {
        self.selection.ordered(&self.catalog.paths(), self.selection_stamp())
    }

    /// Two or more, or zero.
    pub fn selected_count(&self) -> usize {
        self.live_selection().map_or(0, |stamp| self.selection.len(stamp))
    }

    /// The cell of `path` is drawn selected.
    pub fn is_selected(&self, path: &str) -> bool {
        self.live_selection()
            .is_some_and(|stamp| self.selection.contains(path, stamp))
    }

    /// "N selected"; `None` without a selection.
    pub fn selected_count_label(&self) -> Option<String> {
        let count = self.selected_count();
        (count > 0).then(|| self.with_ctx(|ctx| workspace_texts::selected_count(ctx.texts.code(), count)))
    }

    pub(super) fn clear_selection(&mut self) -> ChangeSet {
        if !self.selection.clear() {
            return ChangeSet::default();
        }
        let mut result = self.set_status_text("");
        result.merge(selection_change());
        result
    }

    /// `None`: there is no selection, the command acts on its one photo. `Some`: a batch took it or it was refused. A
    /// running file batch refuses them all: a command that waited for it would act on whatever is on screen afterwards.
    pub(super) fn route_photo_command(&mut self, command: PhotoCommand) -> Option<ChangeSet> {
        self.touch_library_search();
        if self.batch_running() {
            return Some(self.show_operation_busy());
        }
        if self.selected_count() == 0 {
            return None;
        }
        let command = match command {
            PhotoCommand::Metadata(change) => return Some(self.rate_selection(change)),
            PhotoCommand::Collection { name } => return Some(self.add_selection_to_collection(name)),
            PhotoCommand::Export => return Some(self.export_selection()),
            PhotoCommand::Edit(
                edit @ (EditAction::Auto
                | EditAction::Paste
                | EditAction::PasteLens
                | EditAction::PasteGeometry
                | EditAction::ApplyPreset(_)),
            ) => {
                return Some(self.edit_selection(&edit));
            }
            refused => refused,
        };
        self.log
            .info(&format!("Refused while photos are selected: {command:?}"));
        let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::NotWithSelection));
        Some(self.set_failure_status(&text))
    }

    /// Selects exactly `paths`, which the list shows, with the first of them on screen. The caller checked
    /// [`can_select`](Self::can_select), so the show is not parked.
    pub(super) fn select_listed(&mut self, paths: &[String]) -> ChangeSet {
        let Some(first) = paths.first() else {
            return ChangeSet::default();
        };
        let had_selection = self.selected_count() > 0;
        let mut result = ChangeSet::default();
        if !self
            .catalog
            .current()
            .is_some_and(|entry| eq_ignore_case(entry.path(), first))
        {
            result.merge(self.show_core(first, self.folder_load_epoch));
        }
        result.merge(self.select_again(paths));
        // An older message gives way to the count, which the status line reads from the set.
        result.merge(self.set_status_text(""));
        if !had_selection && self.selected_count() > 0 {
            self.load_presets();
        }
        result
    }

    /// The photos of a batch that did not go are selected again (nothing when the current photo is not one of them,
    /// or there is only one).
    pub(super) fn select_again(&mut self, paths: &[String]) -> ChangeSet {
        let Some(current) = self.catalog.current().map(|entry| entry.path().to_owned()) else {
            return ChangeSet::default();
        };
        let stamp = self.selection_stamp();
        self.selection.replace(paths, &current, stamp);
        selection_change()
    }

    /// The current photo was presented: a photo outside the selection ends it for good.
    pub(super) fn follow_selection(&mut self) -> ChangeSet {
        let stamp = self.selection_stamp();
        match self.catalog.current() {
            Some(current) if self.selection.follow(current.path(), stamp) => selection_change(),
            _ => ChangeSet::default(),
        }
    }

    fn selection_stamp(&self) -> ListStamp {
        ListStamp {
            folder: self.folder_load_epoch,
            list: self.catalog.structural_version(),
        }
    }

    /// The Library Grid or Loupe of the workspace layout is shown.
    pub(super) fn selection_view(&self) -> bool {
        !self.is_closed && matches!(self.workspace_keys(), WorkspaceKeys::Loupe | WorkspaceKeys::Grid)
    }

    pub(super) fn can_select(&self) -> bool {
        self.selection_view()
            && self.pending_open.is_none()
            && self.deferred.is_empty()
            && !self.folder_coordinator.pending_order()
    }

    /// The stamp of the selection while it is in use: the view shows it and the current photo is one of it.
    fn live_selection(&self) -> Option<ListStamp> {
        let stamp = self.selection_stamp();
        let current = self.catalog.current()?;
        (self.selection_view() && self.selection.contains(current.path(), stamp)).then_some(stamp)
    }

    fn apply_selection(&mut self, op: SelectOp) -> ChangeSet {
        let Ok(current) = usize::try_from(self.catalog.current_index()) else {
            return ChangeSet::default();
        };
        let visible = self.catalog.paths();
        let stamp = self.selection_stamp();
        let before = self.selection.revision;
        let had_selection = self.selected_count() > 0;
        let next = self.selection.apply(op, &visible, current, stamp);
        if self.selection.revision == before {
            return ChangeSet::default();
        }
        let mut result = ChangeSet::default();
        if let Some(path) = next.and_then(|index| visible.get(index)) {
            result.merge(self.show_core(path, self.folder_load_epoch));
        }
        // An older message gives way to the count, which the status line reads from the set.
        result.merge(self.set_status_text(""));
        result.merge(selection_change());
        // The presets of the menu are otherwise read when edit mode opens.
        if !had_selection && self.selected_count() > 0 {
            self.load_presets();
        }
        result
    }
}

/// The cells and the count in the status line.
fn selection_change() -> ChangeSet {
    let mut result = workspace_change();
    for property in [
        MainProperty::StatusText,
        MainProperty::StatusNeedsAttention,
        MainProperty::IsStatusPanelVisible,
    ] {
        result.main.insert(property);
    }
    result
}
