//! Rust-only, no C# counterpart: the commands that finish a culling session, as entries of the "More tools" menu.
//!
//! - The rejected photos go to the Recycle Bin or to a folder through the batch of the multi-selection (`batch`): the
//!   same question, Recycle Bin checks, journal and single Undo, with every capture group as one photo. Only the shown
//!   photos go; those a filter or a collapsed stack hides stay, and the question says how many. Nothing happens while a
//!   flag of the folder is not read.
//! - In Classic, which has no selection, "select the shown photos" opens the workspace grid with them selected.
//! - In Survey, "keep this one" picks the selected photo and rejects the others as one batch of flags.
//! - "Level the selected photos" is a batch edit (`batch_edit`).

use pr_core::catalog::types::is_video_path;
use pr_core::metadata::{Flag, XmpChange, metadata_key};

use super::batch_rating::EachQuestion;
use super::rating::NamedApply;
use super::state::{ChangeSet, MainViewModel};
use crate::localization::cull_action_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::workspace::layout::WorkspaceView;

/// Start of the menu ids: the entries act on what is shown when the menu opened.
const MENU_ID: &str = "Feature.File.Cull";

fn item(name: &str, text: String, enabled: bool) -> MenuItemModel {
    MenuItemModel {
        id: format!("{MENU_ID}.{name}"),
        kind: MenuItemKind::Command,
        automation_name: Some(text.clone()),
        text,
        shortcut_text: None,
        is_enabled: enabled,
        is_checked: false,
        children: Vec::new(),
    }
}

impl MainViewModel {
    pub(super) fn cull_menu(&self) -> Vec<MenuItemModel> {
        let mut items = Vec::new();
        if self.catalog.count() == 0 {
            return items;
        }
        let code = self.language();
        if self.presenter.survey().is_open() {
            if self.rating_enabled() {
                items.push(item("KeepOne", texts::keep_one(&code), true));
            }
            return items;
        }
        if self.rating_enabled() && self.library_available() {
            // Without every flag read the entries stay on: choosing one reads them.
            let count = self.rejected_photos().map(|found| found.shown.len());
            let enabled = count != Some(0);
            items.push(item("RecycleRejected", texts::recycle_rejected(&code, count), enabled));
            items.push(item("MoveRejected", texts::move_rejected(&code, count), enabled));
        }
        // A selection is of two photos or more.
        if !self.workspace_layout_on() && !self.basic_mode() && self.filter_applied() && self.catalog.count() > 1 {
            let text = texts::select_shown(&code, self.catalog.count());
            items.push(item("SelectShown", text, true));
        }
        if self.selected_count() > 0 && self.edit.source.is_some() {
            items.push(item("Level", texts::level_selected(&code), true));
        }
        items
    }

    pub(super) fn cull_action(&mut self, id: &str) -> ChangeSet {
        let Some(name) = id.strip_prefix(MENU_ID).and_then(|rest| rest.strip_prefix('.')) else {
            return ChangeSet::default();
        };
        match name {
            "RecycleRejected" if self.rating_enabled() => self.recycle_rejected(),
            "MoveRejected" if self.rating_enabled() => self.move_rejected(),
            "SelectShown" => self.select_shown_in_grid(),
            "KeepOne" => self.keep_survey_selection(),
            "Level" => self.level_selection(),
            _ => ChangeSet::default(),
        }
    }

    /// A command over the rejected photos while a flag is unknown: the flags are read, nothing else happens.
    pub(super) fn read_flags_first(&mut self) -> ChangeSet {
        self.request_flags();
        let text = texts::reading_flags(&self.language());
        self.set_status_text(&text)
    }

    pub(super) fn show_no_rejected(&mut self, hidden: usize) -> ChangeSet {
        let text = texts::no_rejected(&self.language(), hidden);
        self.set_status_text(&text)
    }

    /// The workspace grid with every shown photo selected, from where the batch commands act on them.
    pub fn select_shown_in_grid(&mut self) -> ChangeSet {
        if self.is_closed || self.basic_mode() {
            return ChangeSet::default();
        }
        if self.batch_running() {
            return self.show_operation_busy();
        }
        let mut result = ChangeSet::default();
        let shown = self.catalog.paths().to_vec();
        if !self.workspace_layout_on() {
            result.merge(self.switch_layout());
        }
        result.merge(self.show_view(WorkspaceView::Grid));
        // The workspace layout folds the stacks: a folded photo would be left out of what is done to the selection.
        result.merge(self.stacks_open_for(&shown));
        result.merge(self.select_all_shown());
        result
    }

    /// Survey: the selected photo is picked and the others are rejected, as one Undo step; then the survey closes on
    /// the photo after its last one. A photo that shares the sidecar of the kept one (a RAW and its JPEG listed apart)
    /// is not rejected: one write would take the other back.
    pub fn keep_survey_selection(&mut self) -> ChangeSet {
        let survey = self.presenter.survey();
        if !survey.is_open() {
            return ChangeSet::default();
        }
        // A cell may show another member of its entry: the entry is what is flagged.
        let entry_of = |path: &str| {
            usize::try_from(self.catalog.index_of(path))
                .ok()
                .map(|index| (index, self.catalog.path_at(index).to_owned()))
        };
        let Some((_, kept)) = survey.selected_path().and_then(entry_of) else {
            return ChangeSet::default();
        };
        let cells: Vec<(usize, String)> = survey.cells().iter().filter_map(|cell| entry_of(cell.path())).collect();
        let last = cells.iter().map(|(index, _)| *index).max().unwrap_or(0);
        let key = metadata_key(&kept);
        let mut changes = vec![(kept, XmpChange::Flag(Flag::Picked))];
        changes.extend(
            cells
                .into_iter()
                .filter(|(_, path)| metadata_key(path) != key && !is_video_path(path))
                .map(|(_, path)| (path, XmpChange::Flag(Flag::Rejected))),
        );
        if changes.len() < 2 {
            let text = texts::nothing_to_reject(&self.language());
            return self.set_status_text(&text);
        }
        let after = last.saturating_add(1).min(self.catalog.count().saturating_sub(1));
        let next = self.catalog.path_at(after).to_owned();
        match self.apply_to_each(changes, EachQuestion::Flags) {
            NamedApply::Refused(result) => result,
            NamedApply::Started(mut result) => {
                result.merge(self.close_survey());
                result.merge(self.show_core(&next, self.folder_load_epoch));
                result
            }
        }
    }
}
