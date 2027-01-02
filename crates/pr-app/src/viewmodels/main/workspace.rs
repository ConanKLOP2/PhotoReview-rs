//! Rust-only, no C# counterpart (ADR-D-2026-12-24, `docs/WORKSPACE-PLAN.md` sections 1.1 and 1.9, step W4): the state of
//! the workspace layout.
//!
//! Only the layout choice, the panel flags, the cell size, the closed sections and three wishes are stored; module and
//! view are derived from what the window already shows:
//! - module: Develop while edit mode is open, else Library;
//! - view: the open survey (`Compare` when it stands in for a two-photo compare), else Compare, else the grid flag, else
//!   Loupe. The grid flag stays set under Compare and Survey, so closing them returns to the previous view.
//!
//! "Go to Develop" is a remembered wish for one photo: edit mode opens when that photo is on screen; any other view or
//! photo drops it. With the Classic layout the view changes and every workspace command do nothing.
//!
//! `workspace.json` is written on a worker, one write at a time; the latest value wins and a window close waits for it.

use std::cell::RefCell;
use std::sync::Arc;

use pr_core::abstractions::UiAction;
use pr_core::settings::workspace_settings::{
    ClosedSections, LayoutChoice, MAX_CELL_DIP, MIN_CELL_DIP, WorkspaceSettings,
};
use pr_core::text::eq_ignore_case;
use pr_imaging::preload::policy::LOW_RESOURCE_CACHE_BYTES;

use super::navigation::Deferred;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::thumbnails::{EditedThumbnail, ThumbnailDelay, ThumbnailState};
use crate::coordinators::raw_sensor::RawState;
use crate::coordinators::thumbnail_loader::ThumbEvent;
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::input::review_command::{PanelToggle, ReviewCommand, ReviewCommandType};
use crate::input::shortcut_router::WorkspaceKeys;
use crate::menus::edit::EditAction;
use crate::viewmodels::survey::{MIN_SURVEY_CELLS, survey_paths};
use crate::workspace::frame::FrameInfo;
use crate::workspace::layout::{Chrome, Side, WorkspaceModule, WorkspaceView};
use crate::workspace::panels::{self, PanelKind, PanelStates};
use crate::workspace::strip::GridKey;

/// Thread name of the settings write.
const SAVE_THREAD: &str = "PhotoReviewRs.Workspace";

/// What `CellSize` adds or takes, DIP.
const CELL_STEP_DIP: i16 = 20;

/// Thread name of the job that frees the previews the low-resource switch dropped.
const RELEASE_THREAD: &str = "PhotoReviewRs.ReleasePreviews";

/// Where `workspace.json` is written. The file-backed one lives in the shell.
pub trait WorkspaceStore: Send + Sync {
    /// Stores `value`. Runs on a worker thread.
    fn save(&self, value: &WorkspaceSettings) -> std::io::Result<()>;
}

/// What a worker of the workspace reports.
#[derive(Debug)]
pub enum WorkspaceEvent {
    /// The running write ended.
    Saved { result: Result<(), String> },
    /// A worker of the histogram panel answered.
    Histogram(panels::histogram::Event),
    /// A worker of the folders panel answered.
    Folders(panels::folders::Event),
    /// The photo of the lens panel was looked up.
    Lens(panels::lens::Event),
    /// The XMP inside a JPEG was read for the Info panel.
    PhotoInfo(panels::photo_info::Event),
    /// A thumbnail worker answered.
    Thumbnail(ThumbEvent),
    /// A wait of the cells ended.
    ThumbnailDelay(ThumbnailDelay),
    /// The edits of some cells were drawn.
    EditedThumbnails(Vec<EditedThumbnail>),
}

/// One counter per [`PanelKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelRevisions([u64; panels::ALL.len()]);

// By hand: the standard library has no `Default` for arrays of more than 32 entries.
impl Default for PanelRevisions {
    fn default() -> Self {
        Self([0; panels::ALL.len()])
    }
}

impl std::ops::Index<usize> for PanelRevisions {
    type Output = u64;

    fn index(&self, index: usize) -> &u64 {
        &self.0[index]
    }
}

impl std::ops::IndexMut<usize> for PanelRevisions {
    fn index_mut(&mut self, index: usize) -> &mut u64 {
        &mut self.0[index]
    }
}

/// Counters a panel compares to know whether its snapshot is out of date (plan section 1.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Revisions {
    /// The folder load.
    pub folder: i64,
    /// The visible list.
    pub list: i32,
    /// The current index.
    pub index: i32,
    pub collections: u64,
    pub edit: u64,
    pub rating: u64,
    pub language: u64,
    /// Filter and sort values, ticks and reading progress.
    pub library: u64,
    /// The selected photos.
    pub selection: u64,
    /// The edit history of the photo in edit mode; 0 without one. A drag does not change it.
    pub history: u64,
    /// Data of the panels' workers, one counter per [`PanelKind`].
    pub panels: PanelRevisions,
}

/// The workspace state of the view model.
#[derive(Default)]
pub(super) struct WorkspaceState {
    pub(super) settings: WorkspaceSettings,
    pub(super) store: Option<Arc<dyn WorkspaceStore>>,
    /// The Library view is the grid.
    pub(super) grid: bool,
    /// The open survey is the two-photo view of Compare.
    pub(super) compare_by_survey: bool,
    /// The photo Develop waits for.
    pub(super) want_develop: Option<String>,
    saving: bool,
    /// Changed while a write runs: written again after it.
    unsaved: bool,
    /// Window closes that wait for the write.
    waiters: RefCell<Vec<UiAction>>,
    pub(super) collections_rev: u64,
    pub(super) edit_rev: u64,
    pub(super) rating_rev: u64,
    pub(super) language_rev: u64,
    pub(super) library_rev: u64,
    /// The side panel opened last, in the module it was opened in: it stays when only one fits. For this window only.
    wanted_side: Option<(WorkspaceModule, Side)>,
    /// The left and right panels are on screen.
    sides_shown: (bool, bool),
    /// The filter bar of the grid is asked for. For this window only, not in `workspace.json`.
    filter_bar: bool,
    panels_rev: PanelRevisions,
    panel_states: PanelStates,
    pub(super) thumbnails: ThumbnailState,
}

impl MainViewModel {
    /// Connects `workspace.json` with what was read from it. Once, before the first photo; nothing is written here.
    pub fn set_workspace_store(&mut self, store: Arc<dyn WorkspaceStore>, initial: WorkspaceSettings) {
        self.workspace.store = Some(store);
        self.workspace.settings = initial;
        if initial.basic_mode {
            self.presenter.set_edits_suppressed(true);
        }
        if initial.save_cpu_and_ram {
            self.apply_low_resource(true);
        }
    }

    /// `(save CPU and RAM on, UI language code)` for its menu entry; `None` without a settings store (no entry).
    pub fn low_resource_state(&self) -> Option<(bool, String)> {
        self.workspace.store.as_ref()?;
        Some((self.workspace.settings.save_cpu_and_ram, self.language_code()))
    }

    /// Switches "save CPU and RAM", in both layouts, and remembers it.
    pub fn toggle_low_resource(&mut self) -> ChangeSet {
        if self.is_closed || self.workspace.store.is_none() {
            return ChangeSet::default();
        }
        let on = !self.workspace.settings.save_cpu_and_ram;
        self.workspace.settings.save_cpu_and_ram = on;
        self.apply_low_resource(on);
        // After the trim: a whole-folder pass leaves the neighbours as the oldest entries, which are dropped first.
        let index = self.catalog.current_index();
        if index >= 0
            && let Some(preload) = &self.preload_controller
        {
            preload.catalog_changed(&self.catalog);
            // A survey has no preload beside it; a held kick follows by itself.
            if !self.presenter.survey().is_open() && !self.presenter.is_preload_kick_held() {
                drop(preload.preload_around(index));
            }
        }
        self.queue_workspace_save();
        if self.workspace_layout_on() {
            workspace_change()
        } else {
            ChangeSet::default()
        }
    }

    /// Tells the preload and the preview cache. The preload is narrowed before the cache is trimmed, and widened only
    /// after the cache has its room again.
    fn apply_low_resource(&mut self, on: bool) {
        self.presenter.set_raw_low_resource(on);
        self.ai_low_resource(on);
        if on && let Some(preload) = &self.preload_controller {
            preload.set_low_resource(true);
        }
        let evicted = self
            .preview_service
            .set_ram_limit(on.then_some(LOW_RESOURCE_CACHE_BYTES));
        if !on && let Some(preload) = &self.preload_controller {
            preload.set_low_resource(false);
        }
        if !evicted.is_empty() {
            // Freeing gigabytes must not run on the UI thread.
            self.runner.run(RELEASE_THREAD, Box::new(move || drop(evicted)));
        }
    }

    /// `(workspace layout on, UI language code)` for the layout switch; `None` without a settings store (no switch).
    pub fn layout_switch_state(&self) -> Option<(bool, String)> {
        self.workspace.store.as_ref()?;
        Some((self.workspace_layout_on(), self.language_code()))
    }

    /// What the workspace frame and the switch button show.
    pub fn workspace_frame_info(&self) -> FrameInfo {
        let has_images = self.has_images();
        FrameInfo {
            chrome: self.workspace_chrome(),
            switch_available: self.workspace.store.is_some() && !self.basic_mode(),
            has_images,
            develop_available: has_images && self.edit.source.is_some(),
            cropping: self.is_cropping(),
            masking: self.is_masking(),
            picking: self.is_picking_neutral(),
            guiding: self.is_guiding(),
            edit_param: self.key_value(),
            edit_photo: self.edit_photo().map(str::to_owned),
            // The cases in which `show_edit_status` writes another line.
            value_unnamed: self.is_before_shown()
                || matches!(
                    self.presenter.raw_state(),
                    Some(RawState::Developing | RawState::Failed(_))
                ),
            language: self.language_code(),
        }
    }

    pub(super) fn language_code(&self) -> String {
        self.with_ctx(|ctx| ctx.texts.code().to_owned())
    }

    /// The language of the workspace's entry in the right-click menu; `None` in Classic.
    pub fn workspace_menu_language(&self) -> Option<String> {
        self.workspace_layout_on().then(|| self.language_code())
    }

    /// What decides the layout besides the window size.
    pub fn workspace_chrome(&self) -> Chrome {
        let mut settings = self.workspace.settings;
        if !self.workspace_layout_on() {
            settings.layout = LayoutChoice::Classic;
        }
        Chrome {
            settings,
            module: self.workspace_module(),
            view: self.workspace_view(),
            fullscreen: self.viewer.borrow().is_fullscreen(),
            wanted_side: self
                .workspace
                .wanted_side
                .filter(|(module, _)| *module == self.workspace_module())
                .map(|(_, side)| side),
        }
    }

    fn workspace_module(&self) -> WorkspaceModule {
        if self.is_edit_mode() {
            WorkspaceModule::Develop
        } else {
            WorkspaceModule::Library
        }
    }

    /// Which side panels are on screen: a narrow window leaves an open one out.
    pub fn note_sides_shown(&mut self, left: bool, right: bool) {
        self.workspace.sides_shown = (left, right);
    }

    fn workspace_view(&self) -> WorkspaceView {
        if self.presenter.survey().is_open() {
            if self.workspace.compare_by_survey {
                WorkspaceView::Compare
            } else {
                WorkspaceView::Survey
            }
        } else if self.multi_view_visible() {
            WorkspaceView::Compare
        } else if self.workspace.grid {
            WorkspaceView::Grid
        } else {
            WorkspaceView::Loupe
        }
    }

    /// The layout is the workspace one.
    pub(super) fn workspace_layout_on(&self) -> bool {
        !self.basic_mode() && self.workspace.settings.layout == LayoutChoice::Workspace
    }

    /// Which keys the router takes over. Develop counts from the wish on, so that Ctrl+Z never falls through to the
    /// file undo while the photo is on its way.
    pub fn workspace_keys(&self) -> WorkspaceKeys {
        if !self.workspace_layout_on() {
            return WorkspaceKeys::Off;
        }
        if self.is_cropping() {
            return WorkspaceKeys::Crop;
        }
        if self.is_masking() {
            return WorkspaceKeys::Mask;
        }
        if self.is_picking_neutral() {
            return WorkspaceKeys::Pick;
        }
        if self.is_guiding() {
            return WorkspaceKeys::Upright;
        }
        if self.is_edit_mode() || self.develop_wished() {
            return WorkspaceKeys::Develop;
        }
        match self.workspace_view() {
            WorkspaceView::Loupe => WorkspaceKeys::Loupe,
            WorkspaceView::Grid => WorkspaceKeys::Grid,
            WorkspaceView::Compare => WorkspaceKeys::Compare,
            WorkspaceView::Survey => WorkspaceKeys::Survey,
        }
    }

    /// The counters of what panels show.
    pub fn workspace_revisions(&self) -> Revisions {
        Revisions {
            folder: self.folder_load_epoch,
            list: self.catalog.structural_version(),
            index: self.catalog.current_index(),
            collections: self.workspace.collections_rev,
            edit: self.workspace.edit_rev,
            rating: self.workspace.rating_rev,
            language: self.workspace.language_rev,
            library: self.workspace.library_rev,
            selection: self.selection.revision,
            history: self.edit_history_stamp(),
            panels: self.workspace.panels_rev,
        }
    }

    /// Tells the panels with workers which panels are on screen.
    pub fn want_panels(&mut self, visible: &[PanelKind]) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        panels::want(self, visible)
    }

    /// New data of the worker of `kind`: the panels are read again.
    pub fn note_panel_data(&mut self, kind: PanelKind) -> ChangeSet {
        let counter = &mut self.workspace.panels_rev[kind as usize];
        *counter = counter.wrapping_add(1);
        workspace_change()
    }

    /// The state the panels with workers keep, to read.
    pub fn panel_states(&self) -> &PanelStates {
        &self.workspace.panel_states
    }

    /// The state the panels with workers keep.
    pub fn panel_states_mut(&mut self) -> &mut PanelStates {
        &mut self.workspace.panel_states
    }

    /// Where a panel starts its jobs.
    pub fn panel_runner(&self) -> Arc<dyn BackgroundRunner> {
        Arc::clone(&self.runner)
    }

    /// How a job of a panel answers; callable from any thread.
    pub fn panel_sender(&self) -> impl Fn(WorkspaceEvent) + Send + Sync + 'static + use<> {
        let inbox = self.inbox.clone();
        move |event| inbox.send(MainEvent::Workspace(event))
    }

    /// Changes between the Classic and the workspace layout. Photo, zoom, filter, Compare, Survey and the edit session
    /// stay; Classic forgets the grid and a wait for Develop, and ends Before/After (it has no key for it).
    pub fn switch_layout(&mut self) -> ChangeSet {
        if self.is_closed || self.basic_mode() {
            return ChangeSet::default();
        }
        let mut result = workspace_change();
        let to_classic = self.workspace_layout_on();
        let next = if to_classic {
            result.merge(self.leave_workspace_views());
            LayoutChoice::Classic
        } else {
            result.merge(self.leave_unlisted_param(false));
            LayoutChoice::Workspace
        };
        self.workspace.settings.layout = next;
        // The quick edit may stay open across the switch.
        result.merge(self.sync_develop_detail());
        // Classic shows every photo; the workspace layout folds the stacks.
        result.merge(self.sync_stacks());
        self.queue_workspace_save();
        if to_classic {
            result.merge(self.leave_list_for_classic());
        }
        result.workspace = true;
        result
    }

    /// Ends what only the workspace layout can show.
    pub(super) fn leave_workspace_views(&mut self) -> ChangeSet {
        let mut result = self.set_before_after(false);
        result.merge(self.close_crop());
        result.merge(self.close_masks());
        result.merge(self.close_neutral_pick());
        result.merge(self.close_guided_upright());
        self.workspace.grid = false;
        self.forget_develop_wish();
        // Classic never has a selection.
        result.merge(self.clear_selection());
        // Classic has no list for the result.
        result.merge(self.cancel_library_search());
        result.merge(self.leave_unlisted_param(true));
        result
    }

    /// Shows one of the four views. Grid and Loupe first close Compare or Survey and leave edit mode (which saves the
    /// edit).
    pub fn show_view(&mut self, view: WorkspaceView) -> ChangeSet {
        if self.is_closed || !self.workspace_layout_on() {
            return ChangeSet::default();
        }
        self.forget_develop_wish();
        let mut result = match view {
            WorkspaceView::Grid | WorkspaceView::Loupe => {
                let mut result = self.close_multi_view();
                result.merge(self.leave_edit_mode());
                self.workspace.grid = view == WorkspaceView::Grid;
                result
            }
            WorkspaceView::Survey => self.show_survey_view(),
            WorkspaceView::Compare => self.show_two_photos(),
        };
        result.workspace = true;
        self.slideshow_view_changed(&mut result);
        result
    }

    /// Library, or Develop on the selected photo (from any view).
    pub fn show_module(&mut self, module: WorkspaceModule) -> ChangeSet {
        if self.is_closed || !self.workspace_layout_on() {
            return ChangeSet::default();
        }
        let mut result = match module {
            WorkspaceModule::Library => {
                self.forget_develop_wish();
                self.leave_edit_mode()
            }
            WorkspaceModule::Develop => {
                if !self.has_images() || self.edit.source.is_none() {
                    return ChangeSet::default();
                }
                self.forget_develop_wish();
                if self.deferred.is_empty() {
                    let mut result = self.enter_develop();
                    self.slideshow_view_changed(&mut result);
                    return result;
                }
                // Keys still wait to move on: Develop waits behind them, for the photo they lead to.
                let folder_epoch = self.folder_load_epoch;
                self.deferred
                    .push_back((self.next_ticket, Deferred::ShowDevelop { folder_epoch }));
                ChangeSet::default()
            }
        };
        result.workspace = true;
        self.slideshow_view_changed(&mut result);
        result
    }

    /// Develop on the selected photo, now or as soon as it is on screen.
    pub(super) fn enter_develop(&mut self) -> ChangeSet {
        self.workspace.want_develop = None;
        let selected = self.presenter.multi_selected_path().map(str::to_owned);
        let mut result = self.close_multi_view();
        // The selected cell stays the photo, also when it is the other file of a pair.
        if let Some(selected) = selected {
            let shown = self
                .presenter
                .current_presented_path()
                .is_some_and(|path| eq_ignore_case(path, &selected));
            if !shown || self.catalog.index_of(&selected) != self.catalog.current_index() {
                result.merge(self.show_core(&selected, self.folder_load_epoch));
            }
        }
        let Some(photo) = self.action_source() else {
            return result;
        };
        self.workspace.grid = false;
        self.workspace.want_develop = Some(photo);
        result.merge(self.sync_develop_intent());
        result.workspace = true;
        result
    }

    /// Develop is asked for and not open yet: it waits for its photo, or behind keys that wait to move on.
    fn develop_wished(&self) -> bool {
        self.workspace.want_develop.is_some()
            || self
                .deferred
                .iter()
                .any(|(_, command)| matches!(command, Deferred::ShowDevelop { .. }))
    }

    /// Drops a wish for Develop, the parked one included.
    pub(super) fn forget_develop_wish(&mut self) {
        self.workspace.want_develop = None;
        self.deferred
            .retain(|(_, command)| !matches!(command, Deferred::ShowDevelop { .. }));
    }

    /// Opens or closes panels and remembers it.
    pub fn toggle_panels(&mut self, which: PanelToggle) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        let module = self.workspace_module();
        let mut wanted_side = None;
        let panels = &mut self.workspace.settings.panels;
        match which {
            PanelToggle::Sides => {
                let open = !(panels.left || panels.right);
                panels.left = open;
                panels.right = open;
            }
            PanelToggle::All => {
                let open = !(panels.top || panels.left || panels.right || panels.film);
                panels.top = open;
                panels.left = open;
                panels.right = open;
                panels.film = open;
            }
            PanelToggle::Film => panels.film = !panels.film,
            PanelToggle::Left | PanelToggle::Right => {
                let (left_shown, right_shown) = self.workspace.sides_shown;
                let (side, open, left_out) = if which == PanelToggle::Left {
                    (Side::Left, &mut panels.left, !left_shown && right_shown)
                } else {
                    (Side::Right, &mut panels.right, !right_shown && left_shown)
                };
                // Open but left out, because only one side fits: it takes the place of the other one.
                *open = !*open || left_out;
                wanted_side = open.then_some((module, side));
            }
            PanelToggle::Top => panels.top = !panels.top,
        }
        if !matches!(which, PanelToggle::Film | PanelToggle::Top) {
            self.workspace.wanted_side = wanted_side;
        }
        self.queue_workspace_save();
        workspace_change()
    }

    /// The grid's thumbnail size, clamped; written only when it changes.
    pub fn set_cell_size(&mut self, dip: u16) -> ChangeSet {
        let dip = dip.clamp(MIN_CELL_DIP, MAX_CELL_DIP);
        if self.is_closed || dip == self.workspace.settings.cell_dip {
            return ChangeSet::default();
        }
        self.workspace.settings.cell_dip = dip;
        self.queue_workspace_save();
        workspace_change()
    }

    /// The sections that are closed: the stored ones, else those of a new install.
    pub fn closed_sections(&self) -> ClosedSections {
        self.workspace.settings.closed.unwrap_or_else(ClosedSections::initial)
    }

    /// Remembers the closed sections; written only when they change.
    pub fn set_closed_sections(&mut self, set: ClosedSections) -> ChangeSet {
        if self.is_closed || set == self.closed_sections() {
            return ChangeSet::default();
        }
        self.workspace.settings.closed = Some(set);
        self.queue_workspace_save();
        workspace_change()
    }

    /// One routed workspace command. In Classic only the edit keys of its quick edit do something. Commands of later steps (crop) do nothing yet;
    /// `ZoomToggleActual` is a viewport command of the shell.
    pub fn apply_workspace_command(&mut self, command: ReviewCommand) -> ChangeSet {
        let classic_edit = self.is_edit_mode()
            && matches!(
                command.kind,
                ReviewCommandType::EditUndo
                    | ReviewCommandType::EditRedo
                    | ReviewCommandType::ToggleBeforeAfter
                    | ReviewCommandType::CopyEdits
                    | ReviewCommandType::PasteEdits
            );
        if self.is_closed || !(self.workspace_layout_on() || classic_edit) {
            return ChangeSet::default();
        }
        match command.kind {
            ReviewCommandType::ShowGrid => self.show_view(WorkspaceView::Grid),
            ReviewCommandType::ShowLoupe => self.show_view(WorkspaceView::Loupe),
            ReviewCommandType::ShowDevelop => self.show_module(WorkspaceModule::Develop),
            ReviewCommandType::TwoPhotoView => self.show_view(WorkspaceView::Compare),
            ReviewCommandType::TogglePanels => match PanelToggle::from_code(command.action_index) {
                Some(which) => self.toggle_panels(which),
                None => ChangeSet::default(),
            },
            // Rows and pages need the grid's geometry: the shell asks for them and calls `step_by`.
            ReviewCommandType::GridMove => match command.grid_key() {
                Some(GridKey::Left) => self.step_by(-1),
                Some(GridKey::Right) => self.step_by(1),
                _ => ChangeSet::default(),
            },
            ReviewCommandType::CellSize => {
                let delta = match command.action_index.signum() {
                    1 => CELL_STEP_DIP,
                    -1 => -CELL_STEP_DIP,
                    _ => 0,
                };
                let dip = self.workspace.settings.cell_dip.saturating_add_signed(delta);
                self.set_cell_size(dip)
            }
            ReviewCommandType::WorkspaceEscape => self.workspace_escape(),
            ReviewCommandType::SelectAll => self.select_all_shown(),
            ReviewCommandType::CopyEdits => self.apply_edit_action_here(&EditAction::Copy),
            ReviewCommandType::PasteEdits => self.apply_edit_action_here(&EditAction::Paste),
            ReviewCommandType::AutoTone => self.apply_edit_action_here(&EditAction::Auto),
            ReviewCommandType::EditUndo => self.edit_undo(),
            ReviewCommandType::EditRedo => self.edit_redo(),
            ReviewCommandType::ToggleBeforeAfter => self.toggle_before_after(),
            ReviewCommandType::ToggleFilterBar => self.toggle_filter_bar(),
            ReviewCommandType::ToggleCrop => self.toggle_crop(),
            ReviewCommandType::ToggleSpot => self.toggle_spot_here(),
            ReviewCommandType::MaskKey => self.apply_mask_key(command),
            ReviewCommandType::GuideKey => self.apply_guide_key(command),
            ReviewCommandType::CurveDelete => self.curve_delete_key(),
            _ => ChangeSet::default(),
        }
    }

    /// The filter bar above the grid is asked for (`\`). It is drawn in the grid only.
    pub fn library_filter_bar_open(&self) -> bool {
        self.workspace.filter_bar
    }

    fn toggle_filter_bar(&mut self) -> ChangeSet {
        if self.workspace_view() != WorkspaceView::Grid {
            return ChangeSet::default();
        }
        self.workspace.filter_bar = !self.workspace.filter_bar;
        workspace_change()
    }

    /// Esc: the guided upright tool closes without a change; the neutral point picker closes; the mask tool stops picking colours, then closes; the crop frame closes and gives the old crop back; Develop to Loupe; Compare and Survey to the previous view;
    /// a selection is cleared; Loupe to Grid; in the grid nothing. Never closes the window.
    fn workspace_escape(&mut self) -> ChangeSet {
        if self.is_guiding() {
            return self.close_guided_upright();
        }
        if self.is_picking_neutral() {
            return self.close_neutral_pick();
        }
        if self.is_masking() {
            return self.escape_masks();
        }
        if self.is_cropping() {
            return self.cancel_crop();
        }
        if self.is_edit_mode() || self.develop_wished() {
            return self.show_view(WorkspaceView::Loupe);
        }
        if self.multi_view_visible() {
            let mut result = self.close_multi_view();
            result.workspace = true;
            return result;
        }
        if self.selected_count() > 0 {
            return self.clear_selection();
        }
        if self.workspace.grid {
            return ChangeSet::default();
        }
        self.show_view(WorkspaceView::Grid)
    }

    /// Q. Without an open recipe the tool refuses.
    fn toggle_spot_here(&mut self) -> ChangeSet {
        if self.current_is_video() {
            return self.refuse_video();
        }
        let Some(photo) = self.edit_photo().map(str::to_owned) else {
            return ChangeSet::default();
        };
        let epoch = self.folder_load_epoch;
        self.toggle_spot_tool(&photo, epoch)
    }

    fn apply_edit_action_here(&mut self, action: &EditAction) -> ChangeSet {
        let Some(photo) = self.presenter.current_presented_path().map(str::to_owned) else {
            return ChangeSet::default();
        };
        self.apply_edit_action(&photo, self.folder_load_epoch, action)
    }

    /// Closes the survey or Compare.
    fn close_multi_view(&mut self) -> ChangeSet {
        if self.presenter.survey().is_open() {
            self.close_survey()
        } else if self.multi_view_visible() {
            self.toggle_compare()
        } else {
            ChangeSet::default()
        }
    }

    fn show_survey_view(&mut self) -> ChangeSet {
        if self.presenter.survey().is_open() {
            if !std::mem::take(&mut self.workspace.compare_by_survey) {
                return ChangeSet::default();
            }
            // The two photos of Compare may be only a part of the survey.
            let paths = survey_paths(&self.catalog, &self.survey_marks, None);
            let cells = self.presenter.survey().cells();
            let same = paths.len() == cells.len()
                && paths
                    .iter()
                    .zip(cells)
                    .all(|(path, cell)| eq_ignore_case(path, cell.path()));
            if same || paths.len() < MIN_SURVEY_CELLS {
                return ChangeSet::default();
            }
        }
        let paths = self.survey_candidates(None);
        if let Some(refused) = self.survey_refusal(&paths) {
            return refused;
        }
        let mut result = self.close_multi_view();
        result.merge(self.toggle_survey());
        result
    }

    /// Compare of a RAW and JPEG or numbered pair; without one a survey of two photos: the marked ones, else the
    /// current and the next one. Exactly two selected photos come before all of these.
    pub(super) fn show_two_photos(&mut self) -> ChangeSet {
        let survey_open = self.presenter.survey().is_open();
        if (survey_open && self.workspace.compare_by_survey) || (!survey_open && self.multi_view_visible()) {
            return ChangeSet::default();
        }
        let two_selected = self.selected_count() == MIN_SURVEY_CELLS;
        if !two_selected && self.current_has_compare_pair() {
            let mut result = self.close_multi_view();
            result.merge(self.toggle_compare());
            return result;
        }
        let paths = if two_selected {
            self.selected_photos()
        } else {
            let presented = self.presented_path_of_current_entry();
            let mut paths = survey_paths(&self.catalog, &self.survey_marks, presented.as_deref());
            paths.truncate(MIN_SURVEY_CELLS);
            paths
        };
        if let Some(refused) = self.survey_refusal(&paths) {
            return refused;
        }
        let mut result = self.close_multi_view();
        result.merge(self.open_survey_with(paths));
        if self.presenter.survey().is_open() {
            self.workspace.compare_by_survey = true;
        }
        result
    }

    /// What to answer when a survey of `paths` cannot open now; `None` when it can. Asked before an open view is
    /// closed for that survey, so that a refusal leaves the view as it is.
    fn survey_refusal(&mut self, paths: &[String]) -> Option<ChangeSet> {
        if self.file_action_gate.is_held() || !self.queued_file_commands.is_empty() {
            return Some(self.show_operation_busy());
        }
        if paths.is_empty() {
            return Some(self.show_survey_needs_two());
        }
        // As `open_survey_with`, which says nothing here.
        (self.folder_coordinator.pending_order() || !self.deferred.is_empty()).then(ChangeSet::default)
    }

    /// Opens edit mode once the wished photo is on screen; drops the wish when another view or photo came first.
    pub(super) fn sync_develop_intent(&mut self) -> ChangeSet {
        let Some(intent) = self.workspace.want_develop.as_deref() else {
            return ChangeSet::default();
        };
        let index = self.catalog.index_of(intent);
        let stays = !self.is_closed
            && !self.is_edit_mode()
            && !self.multi_view_visible()
            && index >= 0
            && index == self.catalog.current_index();
        if !stays {
            self.workspace.want_develop = None;
            return workspace_change();
        }
        if !self.deferred.is_empty() {
            return ChangeSet::default();
        }
        let is_wished = |path: Option<&str>| path.is_some_and(|path| self.catalog.index_of(path) == index);
        // The picture on screen, not the navigation: the photo before it stays there while this one loads.
        if !is_wished(self.presenter.presented_file_path()) {
            let failed = self.presenter.status_is_error() && is_wished(self.presenter.current_presented_path());
            if failed {
                // The error stays on the status line.
                self.workspace.want_develop = None;
                return workspace_change();
            }
            return ChangeSet::default();
        }
        self.workspace.want_develop = None;
        let mut result = self.toggle_edit_mode();
        result.workspace = true;
        result
    }

    /// A change of the settings is not written yet.
    pub(super) fn workspace_outstanding(&self) -> bool {
        self.workspace.saving || self.workspace.unsaved
    }

    pub(super) fn hold_for_workspace(&self, waiter: UiAction) {
        self.workspace.waiters.borrow_mut().push(waiter);
    }

    pub(super) fn take_workspace_waiters(&self) -> Vec<UiAction> {
        std::mem::take(&mut *self.workspace.waiters.borrow_mut())
    }

    pub(super) fn queue_workspace_save(&mut self) {
        let Some(store) = self.workspace.store.clone() else {
            return;
        };
        if self.workspace.saving {
            self.workspace.unsaved = true;
            return;
        }
        self.workspace.saving = true;
        self.workspace.unsaved = false;
        let value = self.workspace.settings;
        let inbox = self.inbox.clone();
        self.runner.run(
            SAVE_THREAD,
            Box::new(move || {
                let result = catch_job(|| store.save(&value), |text| Err(std::io::Error::other(text)))
                    .map_err(|error| error.to_string());
                inbox.send(MainEvent::Workspace(WorkspaceEvent::Saved { result }));
            }),
        );
    }

    /// A failed write is logged only: the choice stays for this window and a close is not held back.
    pub(super) fn handle_workspace_event(&mut self, event: WorkspaceEvent) -> ChangeSet {
        match event {
            WorkspaceEvent::Saved { result } => self.on_workspace_saved(result),
            WorkspaceEvent::Histogram(event) => panels::histogram::handle_event(self, event),
            WorkspaceEvent::Folders(event) => panels::folders::handle_event(self, event),
            WorkspaceEvent::Lens(event) => panels::lens::handle_event(self, &event),
            WorkspaceEvent::PhotoInfo(event) => panels::photo_info::handle_event(self, event),
            WorkspaceEvent::Thumbnail(event) => self.handle_thumbnail(event),
            WorkspaceEvent::ThumbnailDelay(event) => self.handle_thumbnail_delay(event),
            WorkspaceEvent::EditedThumbnails(drawn) => self.handle_edited_thumbnails(drawn),
        }
    }

    fn on_workspace_saved(&mut self, result: Result<(), String>) -> ChangeSet {
        self.workspace.saving = false;
        if let Err(error) = result {
            self.log
                .error(&format!("Workspace settings could not be saved: {error}"), None);
        }
        if self.workspace.unsaved {
            self.workspace.unsaved = false;
            self.queue_workspace_save();
        } else {
            self.release_idle_waiters();
        }
        ChangeSet::default()
    }
}

/// A change set saying only that the workspace changed.
pub(super) fn workspace_change() -> ChangeSet {
    ChangeSet {
        workspace: true,
        ..ChangeSet::default()
    }
}
