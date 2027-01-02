//! Rust-only, no C# counterpart: the second window on another screen. Its state, events and hooks; `features` calls them.
//!
//! The window itself is the shell's. It reads [`MainViewModel::second_screen_view`] to draw, asks
//! [`MainViewModel::second_screen_key_policy`] about every command of a key pressed in it, and reports moves, closing and
//! failures. `second-screen.json` is read and written on a worker, one write at a time; the latest value wins.

use std::fmt;
use std::io;
use std::sync::Arc;

use pr_core::settings::second_screen::{SavedMonitor, SecondScreenMode, SecondScreenSettings, is_sane_window};
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;
use pr_imaging::decode_types::PlatformImage;

use super::features::FeatureEvent;
use super::selection::SelectKind;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::{FeatureKey, FeatureKeySet};
use crate::input::key_id::KeyId;
use crate::input::primitives::{KeyModifiers, PointD, RectD, SizeD};
use crate::input::review_command::{ReviewCommand, ReviewCommandType};
use crate::input::shortcut_router::{RouteState, ShortcutRouter};
use crate::localization::second_screen_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::overlay::metadata_badge::badge_text;
use crate::windowing::monitor_layout::ScreenRect;
use crate::workspace::interact::{WHEEL_NOTCH, WHEEL_SCROLL_DIP};
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::filmstrip::Cell;
use crate::workspace::panels::grid;

/// Start of every menu id of this feature.
const MENU_ID: &str = "Feature.SecondScreen";
const WORKER: &str = "second-screen";

/// Where `second-screen.json` is kept. Both calls run on a worker.
pub trait SecondScreenStore: Send + Sync {
    fn load(&self) -> SecondScreenSettings;

    fn save(&self, value: &SecondScreenSettings) -> io::Result<()>;
}

/// The photo that stays: the picture as it was when it was locked, later edits left out.
#[derive(Debug)]
struct LockedPicture {
    image: PlatformImage,
    path: String,
    /// Stars, flag and label of that moment.
    marks: String,
}

/// The scroll of the grid of the second window.
#[derive(Debug, Default)]
struct SecondGrid {
    scroll: f64,
    /// What the current photo was last scrolled to for; a scroll by the user stays until that changes.
    followed: Option<grid::Followed>,
}

impl SecondGrid {
    /// The scroll offset for the grid of `count` photos as `key` says, with the current photo revealed when due.
    fn arrange(&mut self, area: RectD, count: usize, key: grid::Followed, current: Option<usize>) -> f64 {
        let geometry = grid::geometry(area, count, key.cell_dip());
        if self.followed != Some(key) {
            self.followed = Some(key);
            if let Some(current) = current {
                self.scroll = geometry.reveal(current, self.scroll);
            }
        }
        self.scroll = self.scroll.clamp(0.0, geometry.max_scroll());
        self.scroll
    }
}

/// The cell of the painted grid under `at` (DIP of the second window).
pub fn second_grid_hit(painted: &grid::Snapshot, at: PointD) -> Option<&Cell> {
    painted.cells.iter().find(|cell| {
        let rect = cell.rect;
        at.x >= rect.x && at.x < rect.right() && at.y >= rect.y && at.y < rect.bottom()
    })
}

#[derive(Default)]
pub(super) struct SecondScreenState {
    store: Option<Arc<dyn SecondScreenStore>>,
    loading: bool,
    /// The settings are read: the menu and the keys are on.
    ready: bool,
    settings: SecondScreenSettings,
    /// What the file holds or is being written.
    saved: SecondScreenSettings,
    saving: bool,
    lock: Option<LockedPicture>,
    grid: SecondGrid,
    /// What the shell did with the open window, when that is not the preference. Never stored.
    shown_full: Option<bool>,
    /// The catalog version at which the locked photo was last seen in the list.
    checked_version: i32,
    /// The lock was dropped by a hook that returns no changes.
    dirty: bool,
    next_monitor: bool,
}

impl SecondScreenState {
    fn full_screen(&self) -> bool {
        self.shown_full.unwrap_or(self.settings.full_screen)
    }
}

impl fmt::Debug for SecondScreenState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecondScreenState")
            .field("ready", &self.ready)
            .field("settings", &self.settings)
            .field("lock", &self.lock)
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum SecondScreenEvent {
    Loaded(SecondScreenSettings),
    Saved(Result<(), String>),
}

/// What the second window draws.
#[derive(Debug, Clone)]
pub enum SecondScreenContent {
    /// Nothing but this sentence, never the previous photo.
    Empty(String),
    /// The picture of the main window.
    Follow,
    Locked {
        image: PlatformImage,
        path: String,
    },
    /// The locked photo beside the current one; `current` is `None` while the main window has no picture.
    Pair {
        locked: PlatformImage,
        locked_path: String,
        current: Option<(PlatformImage, String)>,
    },
    /// The main window shows Compare or Survey: the same cells.
    MainCells,
    Grid,
}

#[derive(Debug, Clone)]
pub struct SecondScreenView {
    pub open: bool,
    pub mode: SecondScreenMode,
    pub full_screen: bool,
    pub follow_zoom: bool,
    /// Empty when there is nothing to say or the caption is off.
    pub caption_text: String,
    pub content: SecondScreenContent,
}

/// What the second window does with the command of a key pressed in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondKeyPolicy {
    /// The main window runs it.
    Pass,
    /// Call [`MainViewModel::second_screen_closed_by_user`].
    CloseSecond,
    /// Call [`MainViewModel::second_screen_toggle_full_screen`].
    ToggleSecondFullScreen,
    /// Call [`MainViewModel::second_screen_refused`].
    Refuse,
    /// Nothing happens.
    Ignore,
}

/// The command writes, moves or edits the current photo (or the last one acted on).
fn changes_a_photo(kind: ReviewCommandType) -> bool {
    use ReviewCommandType as C;
    match kind {
        C::Undo
        | C::RunAction
        | C::Recycle
        | C::MoveToFolder
        | C::CopyToFolder
        | C::RenameFile
        | C::SetRating
        | C::SetFlag
        | C::SetLabel
        | C::ToggleQuickCollection
        | C::MarkForSurvey
        | C::ExportJpeg
        | C::OpenInDefaultEditor
        | C::ToggleEdit
        | C::EditSelect
        | C::EditAdjust
        | C::EditReset
        | C::ShowDevelop
        | C::ToggleCrop
        | C::CopyEdits
        | C::PasteEdits
        | C::EditUndo
        | C::EditRedo
        | C::EditTurn
        | C::AddKeywords
        | C::MaskKey
        | C::ApplyMetadataTemplate
        | C::GuideKey
        | C::CurveDelete
        | C::AutoTone
        | C::ToggleSpot => true,
        C::Fullscreen
        | C::ExitFullscreen
        | C::Close
        | C::NextFolder
        | C::PreviousFolder
        | C::FirstImage
        | C::LastImage
        | C::ToggleCompare
        | C::Skip
        | C::ToggleFit
        | C::ZoomIn
        | C::ZoomOut
        | C::ZoomActualSize
        | C::ToggleInfoOverlay
        | C::Next
        | C::Previous
        | C::ClickZoom
        | C::FitWidth
        | C::FitHeight
        | C::ToggleKeepZoom
        | C::OpenFolder
        | C::CustomZoom
        | C::ToggleCaptureMember
        | C::FitWidth2
        | C::Refresh
        | C::ToggleSurvey
        | C::SurveyPrevious
        | C::SurveyNext
        | C::SurveyDrop
        | C::ShowGrid
        | C::ShowLoupe
        | C::TwoPhotoView
        | C::TogglePanels
        | C::GridMove
        | C::CellSize
        | C::WorkspaceEscape
        | C::ZoomToggleActual
        | C::ToggleFilterBar
        | C::ToggleBeforeAfter
        | C::SelectAll
        | C::Feature
        | C::AppKey => false,
    }
}

/// The command changes the stack of the current photo. Opening and closing a stack only changes the list.
fn changes_a_stack(command: ReviewCommand) -> bool {
    matches!(
        command.feature_key(),
        Some(FeatureKey::StackGroup | FeatureKey::StackUngroup | FeatureKey::StackTop)
    )
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

impl MainViewModel {
    /// Connects the place of the settings. Nothing is read and nothing shows before [`Self::start_second_screen`].
    pub fn set_second_screen_store(&mut self, store: Arc<dyn SecondScreenStore>) {
        self.features.second_screen.store = Some(store);
    }

    /// Reads the settings on a worker; the feature shows once they are here.
    pub fn start_second_screen(&mut self) -> ChangeSet {
        let state = &mut self.features.second_screen;
        let Some(store) = state.store.clone() else {
            return ChangeSet::default();
        };
        if self.is_closed || state.loading || state.ready {
            return ChangeSet::default();
        }
        state.loading = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let settings = catch_job(|| store.load(), |_| SecondScreenSettings::default());
                let event = SecondScreenEvent::Loaded(settings);
                inbox.send(MainEvent::Feature(FeatureEvent::SecondScreen(event)));
            }),
        );
        ChangeSet::default()
    }

    /// The second window is to be open: asked for by the user, and not in Basic mode (which keeps the wish stored).
    pub fn second_screen_wanted(&self) -> bool {
        self.features.second_screen.settings.open && !self.basic_mode()
    }

    /// The settings, for the placement of the window.
    pub fn second_screen_settings(&self) -> &SecondScreenSettings {
        &self.features.second_screen.settings
    }

    pub fn second_screen_view(&self) -> SecondScreenView {
        let settings = &self.features.second_screen.settings;
        let content = self.second_screen_content();
        SecondScreenView {
            open: self.second_screen_wanted(),
            mode: settings.mode,
            full_screen: self.features.second_screen.full_screen(),
            follow_zoom: settings.follow_zoom,
            caption_text: if settings.caption {
                self.second_screen_caption(&content)
            } else {
                String::new()
            },
            content,
        }
    }

    /// The user closed the second window.
    pub fn second_screen_closed_by_user(&mut self) -> ChangeSet {
        let state = &mut self.features.second_screen;
        if !state.settings.open {
            return ChangeSet::default();
        }
        state.settings.open = false;
        state.lock = None;
        state.shown_full = None;
        if matches!(
            state.settings.mode,
            SecondScreenMode::Locked | SecondScreenMode::Compare
        ) {
            state.settings.mode = SecondScreenMode::Loupe;
        }
        self.leave_second_grid();
        self.save_second_screen();
        repaint()
    }

    /// The window could not be opened or was lost.
    pub fn second_screen_failed(&mut self, text: &str) -> ChangeSet {
        let mut result = self.second_screen_closed_by_user();
        result.merge(self.set_failure_status(text));
        result
    }

    /// The user moved the window, or put it on or off the full screen. Not for a placement the program chose.
    pub fn second_screen_placed(&mut self, monitor: SavedMonitor, rect: ScreenRect, full_screen: bool) -> ChangeSet {
        let state = &mut self.features.second_screen;
        if !state.settings.open {
            return ChangeSet::default();
        }
        state.settings.monitor = Some(monitor);
        state.settings.full_screen = full_screen;
        state.shown_full = Some(full_screen);
        let window = [rect.left, rect.top, rect.right, rect.bottom];
        // A full screen rectangle would replace the window to go back to.
        if !full_screen && is_sane_window(window) {
            state.settings.window = Some(window);
        }
        self.save_second_screen();
        repaint()
    }

    pub fn second_screen_toggle_full_screen(&mut self) -> ChangeSet {
        let state = &mut self.features.second_screen;
        if !state.settings.open {
            return ChangeSet::default();
        }
        let full_screen = !state.full_screen();
        state.settings.full_screen = full_screen;
        state.shown_full = Some(full_screen);
        self.save_second_screen();
        repaint()
    }

    /// The shell placed the open window as a plan said, which may not be the preference: one monitor, or the saved one
    /// is gone. The preference and the saved monitor stay.
    pub fn second_screen_shown(&mut self, full_screen: bool) -> ChangeSet {
        let state = &mut self.features.second_screen;
        if !state.settings.open || state.full_screen() == full_screen {
            return ChangeSet::default();
        }
        state.shown_full = Some(full_screen);
        repaint()
    }

    /// True once after "Next monitor" was chosen.
    pub fn second_screen_take_next_monitor(&mut self) -> bool {
        std::mem::take(&mut self.features.second_screen.next_monitor)
    }

    /// The second window shows the current photo at `zoom` device pixels per source pixel: the original is loaded when
    /// the preview is too small for that. The zoom of the main window stays.
    pub fn second_screen_wants_zoom(&mut self, zoom: f64) -> ChangeSet {
        if !self.has_images() {
            return ChangeSet::default();
        }
        let (_, changes) = self.presenter.refresh_zoom_detail(zoom);
        self.finish_presenter_call(changes)
    }

    /// The entries of the right-click menu of the second window: those of the submenu of the main window's menu.
    pub fn second_screen_window_menu(&self) -> Vec<MenuItemModel> {
        self.second_screen_menu()
            .into_iter()
            .next()
            .map_or_else(Vec::new, |menu| menu.children)
    }

    /// The grid over a client of `area` DIP: only the cells on screen, whose thumbnails and badges are asked for. Empty,
    /// and nothing asked, unless the open window is in Grid mode with photos.
    pub fn second_grid_layout(&mut self, area: SizeD) -> grid::Snapshot {
        let settings = &self.features.second_screen.settings;
        let shown = settings.open && settings.mode == SecondScreenMode::Grid;
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: area.width,
            height: area.height,
        };
        if !(shown && self.has_images() && area.width > 0.0 && area.height > 0.0) {
            self.leave_second_grid();
            return grid::Snapshot::default();
        }
        let key = grid::followed(self, area);
        let count = self.catalog.count();
        let current = usize::try_from(self.catalog.current_index()).ok();
        let scroll = self.features.second_screen.grid.arrange(area, count, key, current);
        let shell = ShellSnapshot {
            grid_area: area,
            grid_scroll: scroll,
            ..ShellSnapshot::default()
        };
        let snapshot = grid::read(self, &shell);
        let (visible, ahead) = snapshot.requests();
        self.want_second_thumbnails(visible, ahead);
        snapshot
    }

    /// The wheel over the grid: `delta` as Windows gives it, positive away from the user.
    pub fn second_grid_wheel(&mut self, delta: i32) -> ChangeSet {
        let grid = &mut self.features.second_screen.grid;
        // The next layout stops it at the end.
        grid.scroll = (grid.scroll - f64::from(delta) / f64::from(WHEEL_NOTCH) * WHEEL_SCROLL_DIP).max(0.0);
        repaint()
    }

    /// A click on the cell of `path` of folder load `folder_epoch`: the photo is shown, in every layout. With Ctrl or
    /// Shift it is selected where the main window selects.
    pub fn second_grid_click(&mut self, path: &str, folder_epoch: i64, ctrl: bool, shift: bool) -> ChangeSet {
        let kind = if shift {
            Some(SelectKind::Range)
        } else {
            ctrl.then_some(SelectKind::Toggle)
        };
        match kind {
            Some(kind) if self.can_select() => self.select_photo(path, folder_epoch, kind),
            _ => self.show_photo(path, folder_epoch),
        }
    }

    pub(super) fn leave_second_grid(&mut self) {
        self.features.second_screen.grid = SecondGrid::default();
        self.clear_second_thumbnails();
    }

    /// What the second window does with `command`.
    pub fn second_screen_key_policy(&self, command: ReviewCommand) -> SecondKeyPolicy {
        use ReviewCommandType as C;
        let state = &self.features.second_screen;
        match command.kind {
            C::Close | C::ExitFullscreen | C::WorkspaceEscape => {
                if state.full_screen() {
                    SecondKeyPolicy::ToggleSecondFullScreen
                } else {
                    SecondKeyPolicy::Ignore
                }
            }
            C::Fullscreen => SecondKeyPolicy::ToggleSecondFullScreen,
            C::Feature if command.feature_key() == Some(FeatureKey::SecondToggle) => SecondKeyPolicy::CloseSecond,
            kind => {
                if self.second_screen_hides_current() && (changes_a_photo(kind) || changes_a_stack(command)) {
                    SecondKeyPolicy::Refuse
                } else {
                    SecondKeyPolicy::Pass
                }
            }
        }
    }

    /// The second window shows the locked photo and not the one a command would act on.
    fn second_screen_hides_current(&self) -> bool {
        let state = &self.features.second_screen;
        state.lock.is_some()
            && match state.settings.mode {
                SecondScreenMode::Locked => true,
                SecondScreenMode::Compare => !self.multi_view_visible() && self.current_image().is_none(),
                SecondScreenMode::Loupe | SecondScreenMode::Grid => false,
            }
    }

    /// Says why a key of the second window did nothing.
    pub fn second_screen_refused(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| texts::refused(ctx.texts.code()));
        self.set_status_text(&text)
    }

    fn second_screen_content(&self) -> SecondScreenContent {
        let state = &self.features.second_screen;
        let empty = || SecondScreenContent::Empty(self.with_ctx(|ctx| texts::no_photo(ctx.texts.code())));
        let current = self.current_image();
        match (state.settings.mode, &state.lock) {
            (SecondScreenMode::Grid, _) if self.has_images() => SecondScreenContent::Grid,
            (SecondScreenMode::Locked, Some(lock)) => SecondScreenContent::Locked {
                image: lock.image.clone(),
                path: lock.path.clone(),
            },
            (SecondScreenMode::Loupe | SecondScreenMode::Compare, _) if self.multi_view_visible() => {
                SecondScreenContent::MainCells
            }
            (SecondScreenMode::Compare, Some(lock)) => SecondScreenContent::Pair {
                locked: lock.image.clone(),
                locked_path: lock.path.clone(),
                current: current
                    .cloned()
                    .zip(self.presenter.presented_file_path().map(str::to_owned)),
            },
            (SecondScreenMode::Loupe, _) if current.is_some() => SecondScreenContent::Follow,
            _ => empty(),
        }
    }

    fn second_screen_caption(&self, content: &SecondScreenContent) -> String {
        match content {
            SecondScreenContent::Follow => match self.presenter.presented_file_path() {
                Some(path) => self.second_screen_line(path, &self.second_screen_marks(path), false),
                None => String::new(),
            },
            SecondScreenContent::Locked { .. } | SecondScreenContent::Pair { .. } => self
                .features
                .second_screen
                .lock
                .as_ref()
                .map_or_else(String::new, |lock| {
                    self.second_screen_line(&lock.path, &lock.marks, true)
                }),
            SecondScreenContent::Empty(_) | SecondScreenContent::MainCells | SecondScreenContent::Grid => String::new(),
        }
    }

    /// File name, place in the list, marks and "Locked".
    fn second_screen_line(&self, path: &str, marks: &str, locked: bool) -> String {
        let mut parts = vec![get_file_name(path).to_owned()];
        if let Ok(index) = usize::try_from(self.catalog.index_of(path)) {
            parts.push(format!("{} / {}", index + 1, self.catalog.count()));
        }
        if !marks.is_empty() {
            parts.push(marks.to_owned());
        }
        if locked {
            parts.push(self.with_ctx(|ctx| texts::locked(ctx.texts.code())));
        }
        parts.join("  ")
    }

    fn second_screen_marks(&self, path: &str) -> String {
        if !self.rating_enabled() {
            return String::new();
        }
        let values = self.metadata_value(path);
        self.with_ctx(|ctx| badge_text(&values, ctx.texts.code()))
    }

    /// The single photo on screen, as a picture to keep.
    fn second_screen_picture(&self) -> Option<LockedPicture> {
        if self.multi_view_visible() {
            return None;
        }
        let image = self.current_image()?.clone();
        let path = self.presenter.presented_file_path()?.to_owned();
        let marks = self.second_screen_marks(&path);
        Some(LockedPicture { image, path, marks })
    }

    fn set_second_screen_mode(&mut self, mode: SecondScreenMode) -> ChangeSet {
        match mode {
            SecondScreenMode::Loupe | SecondScreenMode::Grid => self.features.second_screen.lock = None,
            SecondScreenMode::Locked | SecondScreenMode::Compare => {
                if self.features.second_screen.lock.is_none() {
                    let Some(picture) = self.second_screen_picture() else {
                        let text = self.with_ctx(|ctx| texts::nothing_to_lock(ctx.texts.code()));
                        return self.set_status_text(&text);
                    };
                    self.features.second_screen.lock = Some(picture);
                    self.features.second_screen.checked_version = self.catalog.structural_version();
                }
            }
        }
        self.features.second_screen.settings.mode = mode;
        if mode != SecondScreenMode::Grid {
            self.leave_second_grid();
        }
        self.save_second_screen();
        repaint()
    }

    fn toggle_second_screen(&mut self) -> ChangeSet {
        if self.features.second_screen.settings.open {
            return self.second_screen_closed_by_user();
        }
        self.features.second_screen.settings.open = true;
        self.save_second_screen();
        repaint()
    }

    fn toggle_second_screen_lock(&mut self) -> ChangeSet {
        let mode = if self.features.second_screen.lock.is_some() {
            SecondScreenMode::Loupe
        } else {
            SecondScreenMode::Locked
        };
        self.set_second_screen_mode(mode)
    }

    /// The mode after the present one; the two that need a locked photo are left out while there is none to lock.
    fn next_second_screen_mode(&mut self) -> ChangeSet {
        let state = &self.features.second_screen;
        let next = match state.settings.mode {
            SecondScreenMode::Loupe if state.lock.is_some() || self.second_screen_picture().is_some() => {
                SecondScreenMode::Locked
            }
            SecondScreenMode::Loupe => SecondScreenMode::Grid,
            SecondScreenMode::Locked => SecondScreenMode::Compare,
            SecondScreenMode::Compare => SecondScreenMode::Grid,
            SecondScreenMode::Grid => SecondScreenMode::Loupe,
        };
        self.set_second_screen_mode(next)
    }

    fn unlock_second_screen(&mut self) {
        let state = &mut self.features.second_screen;
        if state.lock.take().is_none() {
            return;
        }
        state.settings.mode = SecondScreenMode::Loupe;
        state.dirty = true;
        self.save_second_screen();
    }

    /// The photo is in the list, shown or hidden by a filter.
    fn second_screen_lists(&self, path: &str) -> bool {
        self.catalog.index_of(path) >= 0
            || self.catalog.hidden_entries().iter().any(|entry| {
                eq_ignore_case(entry.path(), path)
                    || entry
                        .capture_group
                        .as_ref()
                        .is_some_and(|group| group.image_paths().iter().any(|member| eq_ignore_case(member, path)))
            })
    }

    fn save_second_screen(&mut self) {
        let state = &mut self.features.second_screen;
        let Some(store) = state.store.clone() else {
            return;
        };
        if !state.ready || state.saving || state.settings == state.saved {
            return;
        }
        state.saving = true;
        state.saved = state.settings.clone();
        let value = state.settings.clone();
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let result = catch_job(|| store.save(&value).map_err(|error| error.to_string()), Err);
                let event = SecondScreenEvent::Saved(result);
                inbox.send(MainEvent::Feature(FeatureEvent::SecondScreen(event)));
            }),
        );
    }

    pub(super) fn second_screen_idle(&self) -> bool {
        !self.features.second_screen.loading && !self.features.second_screen.saving
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn second_screen_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `second_screen_heavy` stays true until it has cleaned up.
    pub(super) fn second_screen_stop_job(&self) {}

    pub(super) fn second_screen_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.second_screen;
        if !state.ready {
            return Vec::new();
        }
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let settings = &state.settings;
        let open = settings.open;
        let item = |name: &str, text: String, checked: bool| MenuItemModel {
            id: format!("{MENU_ID}.{name}"),
            kind: MenuItemKind::Toggle,
            automation_name: Some(text.clone()),
            text,
            shortcut_text: None,
            is_enabled: open,
            is_checked: checked,
            children: Vec::new(),
        };
        let mode = |name: &str, text: String, mode: SecondScreenMode| item(name, text, open && settings.mode == mode);

        let mut toggle = item("Toggle", texts::open(&code), open);
        toggle.is_enabled = true;
        toggle.shortcut_text = self.second_screen_shortcut(FeatureKey::SecondToggle, KeyModifiers::NONE, "F12");
        let mut next = item("NextMonitor", texts::next_monitor(&code), false);
        next.kind = MenuItemKind::Command;
        let mut lock = item("Lock", texts::lock(&code), state.lock.is_some());
        lock.shortcut_text = self.second_screen_shortcut(FeatureKey::SecondLock, KeyModifiers::CONTROL, "Ctrl+F12");

        let title = texts::name(&code);
        vec![MenuItemModel {
            id: MENU_ID.to_owned(),
            kind: MenuItemKind::Submenu,
            automation_name: Some(title.clone()),
            text: title,
            shortcut_text: None,
            is_enabled: true,
            is_checked: false,
            children: vec![
                toggle,
                mode("Mode.Loupe", texts::loupe(&code), SecondScreenMode::Loupe),
                mode("Mode.Locked", texts::locked_mode(&code), SecondScreenMode::Locked),
                mode("Mode.Compare", texts::compare(&code), SecondScreenMode::Compare),
                mode("Mode.Grid", texts::grid(&code), SecondScreenMode::Grid),
                item("FullScreen", texts::full_screen(&code), state.full_screen()),
                next,
                item("FollowZoom", texts::follow_zoom(&code), settings.follow_zoom),
                item("Caption", texts::caption(&code), settings.caption),
                lock,
            ],
        }]
    }

    /// `label` while F12 with `modifiers` reaches the feature, `None` when the user bound it to something else.
    fn second_screen_shortcut(&self, key: FeatureKey, modifiers: KeyModifiers, label: &str) -> Option<String> {
        let settings = self.settings.current();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        let state = RouteState {
            features: [key].into_iter().collect::<FeatureKeySet>(),
            ..self.route_state()
        };
        (router.try_resolve(KeyId::F12, KeyId::NONE, modifiers, state) == Some(ReviewCommand::feature(key)))
            .then(|| label.to_owned())
    }

    pub(super) fn second_screen_action(&mut self, id: &str) -> ChangeSet {
        let Some(name) = id.strip_prefix(MENU_ID).and_then(|rest| rest.strip_prefix('.')) else {
            return ChangeSet::default();
        };
        let state = &mut self.features.second_screen;
        if !state.ready || (!state.settings.open && name != "Toggle") {
            return ChangeSet::default();
        }
        match name {
            "Toggle" => self.toggle_second_screen(),
            "Mode.Loupe" => self.set_second_screen_mode(SecondScreenMode::Loupe),
            "Mode.Locked" => self.set_second_screen_mode(SecondScreenMode::Locked),
            "Mode.Compare" => self.set_second_screen_mode(SecondScreenMode::Compare),
            "Mode.Grid" => self.set_second_screen_mode(SecondScreenMode::Grid),
            "FullScreen" => self.second_screen_toggle_full_screen(),
            "NextMonitor" => {
                state.next_monitor = true;
                repaint()
            }
            "FollowZoom" => {
                state.settings.follow_zoom = !state.settings.follow_zoom;
                self.save_second_screen();
                repaint()
            }
            "Caption" => {
                state.settings.caption = !state.settings.caption;
                self.save_second_screen();
                repaint()
            }
            "Lock" => self.toggle_second_screen_lock(),
            _ => ChangeSet::default(),
        }
    }

    pub(super) fn second_screen_takes(&self, key: FeatureKey) -> bool {
        let state = &self.features.second_screen;
        match key {
            FeatureKey::SecondToggle => state.ready,
            FeatureKey::SecondMode | FeatureKey::SecondLock => state.ready && state.settings.open,
            _ => false,
        }
    }

    pub(super) fn second_screen_key(&mut self, key: FeatureKey) -> ChangeSet {
        if !self.second_screen_takes(key) {
            return ChangeSet::default();
        }
        match key {
            FeatureKey::SecondToggle => self.toggle_second_screen(),
            FeatureKey::SecondMode => self.next_second_screen_mode(),
            FeatureKey::SecondLock => self.toggle_second_screen_lock(),
            _ => ChangeSet::default(),
        }
    }

    pub(super) fn second_screen_event(&mut self, event: SecondScreenEvent) -> ChangeSet {
        let state = &mut self.features.second_screen;
        match event {
            SecondScreenEvent::Loaded(settings) => {
                state.loading = false;
                state.ready = true;
                state.saved = settings.clone();
                state.settings = settings;
                repaint()
            }
            SecondScreenEvent::Saved(result) => {
                state.saving = false;
                if let Err(detail) = result {
                    self.log
                        .error(&format!("Could not save the second screen settings: {detail}"), None);
                }
                // A change made while the worker wrote.
                self.save_second_screen();
                ChangeSet::default()
            }
        }
    }

    pub(super) fn second_screen_pumped(&mut self) -> ChangeSet {
        let version = self.catalog.structural_version();
        let state = &self.features.second_screen;
        let gone = version != state.checked_version
            && state
                .lock
                .as_ref()
                .is_some_and(|lock| !self.second_screen_lists(&lock.path));
        self.features.second_screen.checked_version = version;
        if gone {
            self.unlock_second_screen();
        }
        if std::mem::take(&mut self.features.second_screen.dirty) {
            repaint()
        } else {
            ChangeSet::default()
        }
    }

    pub(super) fn second_screen_source_left(&mut self) {
        self.unlock_second_screen();
    }

    /// The window closes: the stored "open" stays for the next start.
    pub(super) fn second_screen_close(&mut self) {
        self.features.second_screen.lock = None;
        self.features.second_screen.shown_full = None;
        self.leave_second_grid();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn second_screen_cancel(&mut self) -> bool {
        false
    }
}
