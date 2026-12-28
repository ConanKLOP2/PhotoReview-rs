//! Rust-only, no C# counterpart: the slideshow. Its state, events and hooks; `features` calls them.
//!
//! A show is full screen on the Loupe with the info overlay off, both switched through the same calls as their keys,
//! and put back when it ends unless the user switched them meanwhile. The time of a photo starts once that photo is on
//! screen. A selection of two or more photos is shown alone, and is put aside for the length of the show so that a file
//! command acts on the photo on screen only. `slideshow.json` is read and written on a worker.

use std::any::Any;
use std::collections::HashSet;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use pr_core::text::{eq_ignore_case, ignore_case_key};
use serde_json::{Map, Value};

use super::features::FeatureEvent;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::input::feature_keys::FeatureKey;
use crate::input::shortcut_router::WorkspaceKeys;
use crate::localization::slideshow_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::video::controller::PauseReason;
use crate::workspace::layout::{WorkspaceModule, WorkspaceView};

/// Start of every menu id of this feature.
const MENU_ID: &str = "Feature.Slideshow";
const WORKER: &str = "slideshow";
const TIMER_THREAD: &str = "PhotoReviewRs.Slideshow";

/// The times a photo can stay, in seconds.
const INTERVALS: [u32; 6] = [2, 3, 5, 10, 20, 60];
const DEFAULT_INTERVAL: u32 = 5;

/// What `slideshow.json` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlideshowSettings {
    /// Seconds a photo stays.
    pub interval: u32,
    pub repeat: bool,
    pub shuffle: bool,
}

impl Default for SlideshowSettings {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            repeat: true,
            shuffle: false,
        }
    }
}

impl SlideshowSettings {
    /// From the fields of the file; a missing or wrong field takes its default.
    pub fn from_fields(fields: &Map<String, Value>) -> Self {
        let default = Self::default();
        let interval = fields
            .get("intervalSeconds")
            .and_then(Value::as_u64)
            .and_then(|value| INTERVALS.into_iter().find(|&known| u64::from(known) == value));
        let flag = |name: &str, default: bool| fields.get(name).and_then(Value::as_bool).unwrap_or(default);
        Self {
            interval: interval.unwrap_or(default.interval),
            repeat: flag("repeat", default.repeat),
            shuffle: flag("shuffle", default.shuffle),
        }
    }

    /// Puts the values into the fields of the file; fields it does not know stay.
    pub fn write_fields(&self, fields: &mut Map<String, Value>) {
        fields.insert("intervalSeconds".to_owned(), self.interval.into());
        fields.insert("repeat".to_owned(), self.repeat.into());
        fields.insert("shuffle".to_owned(), self.shuffle.into());
    }
}

/// Where `slideshow.json` is kept. Both calls run on a worker.
pub trait SlideshowStore: Send + Sync {
    fn load(&self) -> SlideshowSettings;

    fn save(&self, value: &SlideshowSettings) -> io::Result<()>;
}

/// The wait for the next photo.
pub trait SlideTimer: Send + Sync {
    /// Calls `fire` once after `time`, unless the returned handle is dropped first.
    fn start(&self, time: Duration, fire: Box<dyn FnOnce() + Send>) -> Box<dyn Send>;
}

/// Keeps the display on while something plays.
pub trait KeepAwake {
    /// The display stays on until the returned guard is dropped.
    fn hold(&self) -> Box<dyn Any>;
}

/// The production timer: a thread that ends as soon as its handle is dropped.
pub(super) struct RunnerTimer(pub(super) Arc<dyn BackgroundRunner>);

impl SlideTimer for RunnerTimer {
    fn start(&self, time: Duration, fire: Box<dyn FnOnce() + Send>) -> Box<dyn Send> {
        let (cancel, cancelled) = mpsc::channel::<()>();
        self.0.run(
            TIMER_THREAD,
            Box::new(move || {
                if cancelled.recv_timeout(time) == Err(RecvTimeoutError::Timeout) {
                    fire();
                }
            }),
        );
        Box::new(cancel)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The photo is not on screen yet.
    Waiting,
    /// The photo is on screen and its time runs.
    Showing,
    Paused,
}

/// The view a show was started from, when it was not the Loupe.
#[derive(Debug, Clone, Copy)]
enum EarlierView {
    Grid,
    Compare,
    Survey,
    Develop,
}

/// Why a show ends, which says what is put back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Full screen, overlay, selection and view.
    Stopped,
    /// A dialog opens for the photo on screen: full screen and overlay only, so that it keeps to that photo.
    Interrupted,
    /// Another folder or list: full screen, overlay and the grid.
    SourceLeft,
    /// The window closes: full screen and overlay, nothing to repaint.
    Closed,
}

struct Run {
    /// The photos of a selection; `None`: the shown list, as it is at each step.
    selected: Option<Vec<String>>,
    made_full_screen: bool,
    hid_overlay: bool,
    earlier: Option<EarlierView>,
    phase: Phase,
    /// The current photo the phase is about.
    photo: String,
    /// The photos of this round of a random order.
    seen: HashSet<String>,
    /// The photos that did not load since one last did.
    broken: HashSet<String>,
    /// Dropping it cancels the wait.
    wait: Option<Box<dyn Send>>,
    _awake: Option<Box<dyn Any>>,
}

#[derive(Default)]
pub(super) struct SlideshowState {
    store: Option<Arc<dyn SlideshowStore>>,
    timer: Option<Arc<dyn SlideTimer>>,
    keep_awake: Option<Box<dyn KeepAwake>>,
    loading: bool,
    /// The settings are read: the menu is on.
    ready: bool,
    saving: bool,
    /// Changed while a write runs: written again after it.
    unsaved: bool,
    settings: SlideshowSettings,
    run: Option<Run>,
    /// Numbers the waits; the answer of an older one is dropped.
    generation: u64,
    /// Changes of an end that its caller could not return.
    owed: ChangeSet,
}

impl fmt::Debug for SlideshowState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlideshowState")
            .field("ready", &self.ready)
            .field("settings", &self.settings)
            .field("phase", &self.run.as_ref().map(|run| run.phase))
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum SlideshowEvent {
    Loaded(SlideshowSettings),
    Saved(Result<(), String>),
    /// The wait with this number ended.
    Elapsed(u64),
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

fn menu_item(name: &str, kind: MenuItemKind, text: String) -> MenuItemModel {
    MenuItemModel {
        id: format!("{MENU_ID}.{name}"),
        kind,
        automation_name: Some(text.clone()),
        text,
        shortcut_text: None,
        is_enabled: true,
        is_checked: false,
        children: Vec::new(),
    }
}

impl MainViewModel {
    /// Gives the place of `slideshow.json` and reads it on a worker; the menu entry shows once it is read.
    pub fn set_slideshow_store(&mut self, store: Arc<dyn SlideshowStore>) {
        self.features.slideshow.store = Some(Arc::clone(&store));
        self.features.slideshow.loading = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let settings = catch_job(|| store.load(), |_| SlideshowSettings::default());
                let event = SlideshowEvent::Loaded(settings);
                inbox.send(MainEvent::Feature(FeatureEvent::Slideshow(event)));
            }),
        );
    }

    /// Replaces the thread that times the photos.
    pub fn set_slideshow_timer(&mut self, timer: Arc<dyn SlideTimer>) {
        self.features.slideshow.timer = Some(timer);
    }

    /// What keeps the display on during a show.
    pub fn set_slideshow_keep_awake(&mut self, keep_awake: Box<dyn KeepAwake>) {
        self.features.slideshow.keep_awake = Some(keep_awake);
    }

    /// A dialog opens that is not about the photo on screen: a running show ends and everything is put back.
    pub fn slideshow_stop_for_dialog(&mut self) -> ChangeSet {
        let mut result = self.video_pause(PauseReason::Dialog);
        result.merge(self.slideshow_end(End::Stopped));
        result
    }

    /// A show runs or is paused.
    pub(super) fn slideshow_running(&self) -> bool {
        self.features.slideshow.run.is_some()
    }

    /// The view or the edit mode changed: a show that no longer fits ends at once, not at the next pump.
    pub(super) fn slideshow_view_changed(&mut self, result: &mut ChangeSet) {
        if self.features.slideshow.run.is_some() && !self.slideshow_view_fits() {
            result.merge(self.slideshow_end(End::Stopped));
        }
    }

    /// A dialog about the photo on screen opens: a running show ends.
    pub(super) fn slideshow_interrupt(&mut self) -> ChangeSet {
        self.slideshow_end(End::Interrupted)
    }

    fn slideshow_start(&mut self) -> ChangeSet {
        if self.is_closed || self.features.slideshow.run.is_some() || !self.has_images() {
            return ChangeSet::default();
        }
        if self.pending_open.is_some() || self.slideshow_must_wait() {
            return self.show_operation_busy();
        }
        let workspace = self.workspace_layout_on();
        let earlier = if self.is_edit_mode() {
            Some(EarlierView::Develop)
        } else if self.presenter.survey().is_open() && !self.workspace.compare_by_survey {
            Some(EarlierView::Survey)
        } else if self.multi_view_visible() {
            Some(EarlierView::Compare)
        } else if self.workspace.grid {
            Some(EarlierView::Grid)
        } else {
            None
        };
        let earlier = earlier.filter(|_| workspace);

        let mut result = repaint();
        if workspace {
            result.merge(self.show_view(WorkspaceView::Loupe));
        } else {
            if self.presenter.survey().is_open() {
                result.merge(self.close_survey());
            } else if self.multi_view_visible() {
                result.merge(self.toggle_compare());
            }
            result.merge(self.leave_edit_mode());
        }
        let selected = (self.selected_count() >= 2).then(|| self.selected_photos());
        result.merge(self.clear_selection());

        let made_full_screen = !self.viewer.borrow().is_fullscreen();
        if made_full_screen {
            result.merge(self.toggle_fullscreen());
        }
        let hid_overlay = self.settings.current().show_info_overlay;
        if hid_overlay {
            result.merge(self.toggle_info_overlay());
        }
        let awake = self.features.slideshow.keep_awake.as_ref().map(|keep| keep.hold());
        self.features.slideshow.run = Some(Run {
            selected,
            made_full_screen,
            hid_overlay,
            earlier,
            phase: Phase::Waiting,
            photo: String::new(),
            seen: HashSet::new(),
            broken: HashSet::new(),
            wait: None,
            _awake: awake,
        });
        result.merge(self.slideshow_follow());
        result
    }

    /// Ends the show, if one runs, and puts back what it changed and the user did not.
    fn slideshow_end(&mut self, why: End) -> ChangeSet {
        let Some(run) = self.features.slideshow.run.take() else {
            return ChangeSet::default();
        };
        let mut result = repaint();
        if why == End::Closed {
            if run.made_full_screen {
                self.viewer.borrow_mut().set_fullscreen(false);
            }
            if run.hid_overlay && !self.settings.current().show_info_overlay {
                let edit = self.settings.begin_edit(|settings| settings.show_info_overlay = true);
                if let Err(error) = self.settings.commit_edit(edit) {
                    self.log.error("Could not save the info overlay setting", Some(&error));
                }
            }
            return result;
        }
        if run.made_full_screen && self.viewer.borrow().is_fullscreen() {
            result.merge(self.exit_fullscreen());
        }
        if run.hid_overlay && !self.settings.current().show_info_overlay {
            result.merge(self.toggle_info_overlay());
        }
        match why {
            End::Stopped => {
                if let Some(selected) = &run.selected {
                    let listed: Vec<String> = selected
                        .iter()
                        .filter(|path| self.catalog.index_of(path) >= 0)
                        .cloned()
                        .collect();
                    // A selection made meanwhile is the user's.
                    if listed.len() >= 2 && self.selected_count() == 0 {
                        // The photo on screen may be outside it: then the first of it is shown again.
                        let inside = self
                            .slideshow_current()
                            .is_some_and(|current| listed.iter().any(|path| eq_ignore_case(path, &current)));
                        if inside || !self.can_select() {
                            result.merge(self.select_again(&listed));
                        } else {
                            result.merge(self.select_listed(&listed));
                        }
                    }
                }
                // Only while the user has not left the Loupe.
                if self.slideshow_view_fits() {
                    match run.earlier {
                        Some(EarlierView::Grid) => result.merge(self.show_view(WorkspaceView::Grid)),
                        Some(EarlierView::Compare) => result.merge(self.show_view(WorkspaceView::Compare)),
                        Some(EarlierView::Survey) => result.merge(self.show_view(WorkspaceView::Survey)),
                        Some(EarlierView::Develop) => result.merge(self.show_module(WorkspaceModule::Develop)),
                        None => {}
                    }
                }
            }
            End::SourceLeft => {
                if matches!(run.earlier, Some(EarlierView::Grid)) {
                    result.merge(self.show_view(WorkspaceView::Grid));
                }
            }
            End::Interrupted | End::Closed => {}
        }
        result
    }

    /// One photo on the Loupe, not being edited.
    fn slideshow_view_fits(&self) -> bool {
        !self.is_closed
            && !self.is_edit_mode()
            // Develop that was asked for and waits for its photo.
            && self.workspace_keys() != WorkspaceKeys::Develop
            && !self.multi_view_visible()
            && !(self.workspace_layout_on() && self.workspace.grid)
    }

    /// A file command or keys are under way: the next photo waits for them.
    fn slideshow_must_wait(&self) -> bool {
        !self.deferred.is_empty() || !self.queued_file_commands.is_empty() || self.file_action_gate.is_held()
    }

    fn slideshow_current(&self) -> Option<String> {
        self.catalog.current().map(|entry| entry.path().to_owned())
    }

    /// The photos of the show that are listed now.
    fn slideshow_list(&self) -> Vec<String> {
        match self
            .features
            .slideshow
            .run
            .as_ref()
            .and_then(|run| run.selected.as_ref())
        {
            Some(selected) => selected
                .iter()
                .filter(|path| self.catalog.index_of(path) >= 0)
                .cloned()
                .collect(),
            None => self.catalog.paths().to_vec(),
        }
    }

    fn slideshow_has_photos(&self) -> bool {
        match self
            .features
            .slideshow
            .run
            .as_ref()
            .and_then(|run| run.selected.as_ref())
        {
            Some(selected) => selected.iter().any(|path| self.catalog.index_of(path) >= 0),
            None => self.catalog.count() > 0,
        }
    }

    /// `Some(true)`: the current photo is on screen; `Some(false)`: it did not load; `None`: not known yet.
    fn slideshow_loaded(&self) -> Option<bool> {
        // The edited picture is still being made: what is on screen is not the photo yet.
        if self.presenter.is_current_photo_loading() || self.presenter.is_developing_current() {
            return None;
        }
        let presented = self.presenter.current_presented_path()?;
        if self.catalog.index_of(presented) != self.catalog.current_index() {
            return None;
        }
        let on_screen = self
            .presenter
            .presented_file_path()
            .is_some_and(|path| eq_ignore_case(path, presented));
        if on_screen {
            Some(true)
        } else {
            self.presenter.status_is_error().then_some(false)
        }
    }

    /// Brings the show up to what is on screen: ends it, restarts the time for another photo, starts the time once the
    /// photo is there, or passes a photo that does not load.
    fn slideshow_follow(&mut self) -> ChangeSet {
        if self.features.slideshow.run.is_none() {
            return ChangeSet::default();
        }
        if !self.slideshow_view_fits() || !self.slideshow_has_photos() {
            return self.slideshow_end(End::Stopped);
        }
        let Some(current) = self.slideshow_current() else {
            return ChangeSet::default();
        };
        if self.slideshow_left_selection(&current) {
            // The next selected photo, once the file command is over.
            return if self.slideshow_must_wait() {
                ChangeSet::default()
            } else {
                self.slideshow_advance()
            };
        }
        let Some(run) = self.features.slideshow.run.as_mut() else {
            return ChangeSet::default();
        };
        if !eq_ignore_case(&run.photo, &current) {
            run.photo.clone_from(&current);
            run.wait = None;
            if run.phase != Phase::Paused {
                run.phase = Phase::Waiting;
            }
        }
        if run.phase != Phase::Waiting {
            return ChangeSet::default();
        }
        match self.slideshow_loaded() {
            None => ChangeSet::default(),
            Some(true) => {
                if let Some(run) = self.features.slideshow.run.as_mut() {
                    run.broken.clear();
                    run.seen.insert(ignore_case_key(&current));
                }
                self.slideshow_arm();
                ChangeSet::default()
            }
            Some(false) => {
                let list = self.slideshow_list();
                let Some(run) = self.features.slideshow.run.as_mut() else {
                    return ChangeSet::default();
                };
                run.seen.insert(ignore_case_key(&current));
                run.broken.insert(ignore_case_key(&current));
                if !list.iter().all(|path| run.broken.contains(&ignore_case_key(path))) {
                    return self.slideshow_advance();
                }
                let mut result = self.slideshow_end(End::Stopped);
                let text = texts::none_shown(&self.language());
                result.merge(self.set_failure_status(&text));
                result
            }
        }
    }

    /// The photo of a selection's show left the list (deleted or moved) and another one, not selected, is on screen.
    /// A paused show stays where it is.
    fn slideshow_left_selection(&self, current: &str) -> bool {
        let Some(run) = self.features.slideshow.run.as_ref() else {
            return false;
        };
        run.selected.is_some()
            && run.phase != Phase::Paused
            && !run.photo.is_empty()
            && self.catalog.index_of(&run.photo) < 0
            && !self.slideshow_list().iter().any(|path| eq_ignore_case(path, current))
    }

    /// Starts the time of the photo on screen.
    fn slideshow_arm(&mut self) {
        let state = &mut self.features.slideshow;
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        let time = Duration::from_secs(u64::from(state.settings.interval));
        let timer = state
            .timer
            .clone()
            .unwrap_or_else(|| Arc::new(RunnerTimer(Arc::clone(&self.runner))) as Arc<dyn SlideTimer>);
        let Some(run) = state.run.as_mut() else {
            return;
        };
        let inbox = self.inbox.clone();
        run.phase = Phase::Showing;
        run.wait = Some(timer.start(
            time,
            Box::new(move || {
                let event = SlideshowEvent::Elapsed(generation);
                inbox.send(MainEvent::Feature(FeatureEvent::Slideshow(event)));
            }),
        ));
    }

    /// The photo after the current one; `None` when the show is at its end.
    fn slideshow_target(&mut self, current: &str) -> Option<String> {
        let list = self.slideshow_list();
        let settings = self.features.slideshow.settings;
        if !settings.shuffle {
            let index = self.catalog.current_index();
            let after = list.iter().find(|path| self.catalog.index_of(path) > index);
            return after.or_else(|| list.first().filter(|_| settings.repeat)).cloned();
        }
        let generation = self.features.slideshow.generation;
        let run = self.features.slideshow.run.as_mut()?;
        let broken = &run.broken;
        let other = |path: &&String| !eq_ignore_case(path, current) && !broken.contains(&ignore_case_key(path));
        let mut open: Vec<&String> = list
            .iter()
            .filter(other)
            .filter(|path| !run.seen.contains(&ignore_case_key(path)))
            .collect();
        if open.is_empty() {
            if !settings.repeat {
                return None;
            }
            // A new round; it does not begin with the photo on screen.
            run.seen.clear();
            open = list.iter().filter(other).collect();
        }
        if open.is_empty() {
            return list.first().cloned();
        }
        let random = RandomState::new().hash_one(generation);
        let pick = u64::try_from(open.len())
            .ok()
            .and_then(|len| random.checked_rem(len))
            .and_then(|pick| usize::try_from(pick).ok())?;
        open.get(pick).map(|path| (*path).clone())
    }

    fn slideshow_advance(&mut self) -> ChangeSet {
        let Some(current) = self.slideshow_current() else {
            return ChangeSet::default();
        };
        let Some(target) = self.slideshow_target(&current) else {
            return self.slideshow_end(End::Stopped);
        };
        if eq_ignore_case(&target, &current) {
            // The only photo stays.
            self.slideshow_arm();
            return ChangeSet::default();
        }
        // The show's own step is not the user's navigation: warnings and failure messages stay.
        let journal_warning = self.journal_warning;
        let open_notice = self.open_notice.clone();
        let failure = self.event_status.failed.then(|| self.event_status.clone());
        let mut result = self.show_photo(&target, self.folder_load_epoch);
        self.journal_warning = journal_warning;
        self.open_notice = open_notice;
        if let Some(failure) = failure {
            self.event_status = failure;
        }
        match self.slideshow_current() {
            Some(now) if !eq_ignore_case(&now, &current) => {
                if let Some(run) = self.features.slideshow.run.as_mut() {
                    run.photo = now;
                    run.phase = Phase::Waiting;
                    run.wait = None;
                }
            }
            // The step was refused or waits: try again after another interval.
            _ => self.slideshow_arm(),
        }
        result.merge(repaint());
        result
    }

    fn slideshow_toggle_pause(&mut self) -> ChangeSet {
        let Some(run) = self.features.slideshow.run.as_mut() else {
            return ChangeSet::default();
        };
        run.wait = None;
        if run.phase == Phase::Paused {
            run.phase = Phase::Waiting;
        } else {
            run.phase = Phase::Paused;
        }
        let mut result = repaint();
        result.merge(self.slideshow_follow());
        result
    }

    fn slideshow_change_settings(&mut self, change: impl FnOnce(&mut SlideshowSettings)) -> ChangeSet {
        let state = &mut self.features.slideshow;
        let before = state.settings;
        change(&mut state.settings);
        if state.settings == before {
            return ChangeSet::default();
        }
        let retime = state.settings.interval != before.interval
            && state.run.as_ref().is_some_and(|run| run.phase == Phase::Showing);
        self.save_slideshow();
        if retime {
            self.slideshow_arm();
        }
        repaint()
    }

    fn save_slideshow(&mut self) {
        let state = &mut self.features.slideshow;
        let Some(store) = state.store.clone() else {
            return;
        };
        if state.saving {
            state.unsaved = true;
            return;
        }
        state.saving = true;
        state.unsaved = false;
        let value = state.settings;
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let result = catch_job(|| store.save(&value).map_err(|error| error.to_string()), Err);
                let event = SlideshowEvent::Saved(result);
                inbox.send(MainEvent::Feature(FeatureEvent::Slideshow(event)));
            }),
        );
    }

    pub(super) fn slideshow_idle(&self) -> bool {
        !self.features.slideshow.loading && !self.features.slideshow.saving
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn slideshow_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `slideshow_heavy` stays true until it has cleaned up.
    pub(super) fn slideshow_stop_job(&self) {}

    pub(super) fn slideshow_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.slideshow;
        if !state.ready || (state.run.is_none() && !self.has_images()) {
            return Vec::new();
        }
        let code = self.language();
        let mut children = Vec::new();
        match &state.run {
            Some(run) => {
                let text = if run.phase == Phase::Paused {
                    texts::resume(&code)
                } else {
                    texts::pause(&code)
                };
                let mut pause = menu_item("Pause", MenuItemKind::Command, text);
                pause.shortcut_text = Some("Space".to_owned());
                let mut stop = menu_item("Stop", MenuItemKind::Command, texts::stop(&code));
                stop.shortcut_text = Some("Esc".to_owned());
                children.extend([pause, stop]);
            }
            None => children.push(menu_item("Start", MenuItemKind::Command, texts::start(&code))),
        }
        let mut interval = menu_item("Interval", MenuItemKind::Submenu, texts::interval(&code));
        interval.children = INTERVALS
            .into_iter()
            .map(|seconds| {
                let name = format!("Interval.{seconds}");
                let mut item = menu_item(&name, MenuItemKind::Toggle, texts::seconds(&code, seconds));
                item.is_checked = state.settings.interval == seconds;
                item
            })
            .collect();
        let mut repeat = menu_item("Repeat", MenuItemKind::Toggle, texts::repeat(&code));
        repeat.is_checked = state.settings.repeat;
        let mut shuffle = menu_item("Shuffle", MenuItemKind::Toggle, texts::shuffle(&code));
        shuffle.is_checked = state.settings.shuffle;
        children.extend([interval, repeat, shuffle]);

        let title = texts::name(&code);
        vec![MenuItemModel {
            id: MENU_ID.to_owned(),
            kind: MenuItemKind::Submenu,
            automation_name: Some(title.clone()),
            text: title,
            shortcut_text: None,
            is_enabled: true,
            is_checked: false,
            children,
        }]
    }

    pub(super) fn slideshow_action(&mut self, id: &str) -> ChangeSet {
        let Some(name) = id.strip_prefix(MENU_ID).and_then(|rest| rest.strip_prefix('.')) else {
            return ChangeSet::default();
        };
        if !self.features.slideshow.ready || self.is_closed {
            return ChangeSet::default();
        }
        match name {
            "Start" => self.slideshow_start(),
            "Stop" => self.slideshow_end(End::Stopped),
            "Pause" => self.slideshow_toggle_pause(),
            "Repeat" => self.slideshow_change_settings(|settings| settings.repeat = !settings.repeat),
            "Shuffle" => self.slideshow_change_settings(|settings| settings.shuffle = !settings.shuffle),
            _ => {
                let seconds = name
                    .strip_prefix("Interval.")
                    .and_then(|text| text.parse::<u32>().ok())
                    .filter(|seconds| INTERVALS.contains(seconds));
                match seconds {
                    Some(seconds) => self.slideshow_change_settings(|settings| settings.interval = seconds),
                    None => ChangeSet::default(),
                }
            }
        }
    }

    pub(super) fn slideshow_takes(&self, key: FeatureKey) -> bool {
        matches!(key, FeatureKey::SlidePause | FeatureKey::SlideStop)
            && self.features.slideshow.run.is_some()
            && self.slideshow_view_fits()
    }

    pub(super) fn slideshow_key(&mut self, key: FeatureKey) -> ChangeSet {
        match key {
            FeatureKey::SlidePause => self.slideshow_toggle_pause(),
            FeatureKey::SlideStop => self.slideshow_end(End::Stopped),
            _ => ChangeSet::default(),
        }
    }

    pub(super) fn slideshow_event(&mut self, event: SlideshowEvent) -> ChangeSet {
        match event {
            SlideshowEvent::Loaded(settings) => {
                let state = &mut self.features.slideshow;
                state.loading = false;
                state.ready = true;
                state.settings = settings;
                repaint()
            }
            SlideshowEvent::Saved(result) => {
                self.features.slideshow.saving = false;
                if let Err(detail) = result {
                    self.log
                        .error(&format!("Could not save the slideshow settings: {detail}"), None);
                }
                if self.features.slideshow.unsaved {
                    self.save_slideshow();
                }
                ChangeSet::default()
            }
            SlideshowEvent::Elapsed(generation) => {
                let state = &self.features.slideshow;
                let current = state.generation == generation;
                let Some(run) = state.run.as_ref().filter(|run| current && run.phase == Phase::Showing) else {
                    return ChangeSet::default();
                };
                let same_photo = self
                    .catalog
                    .current()
                    .is_some_and(|entry| eq_ignore_case(entry.path(), &run.photo));
                if !same_photo || !self.slideshow_view_fits() {
                    // Another photo gets its whole time; another view ends the show.
                    self.slideshow_follow()
                } else if self.slideshow_must_wait() {
                    self.slideshow_arm();
                    ChangeSet::default()
                } else {
                    self.slideshow_advance()
                }
            }
        }
    }

    pub(super) fn slideshow_pumped(&mut self) -> ChangeSet {
        let mut result = std::mem::take(&mut self.features.slideshow.owed);
        result.merge(self.slideshow_follow());
        result
    }

    pub(super) fn slideshow_source_left(&mut self) {
        let changes = self.slideshow_end(End::SourceLeft);
        self.features.slideshow.owed.merge(changes);
    }

    pub(super) fn slideshow_close(&mut self) {
        self.slideshow_end(End::Closed);
    }

    /// Esc: true when this call stopped something.
    pub(super) fn slideshow_cancel(&mut self) -> bool {
        // Esc arrives as `FeatureKey::SlideStop`, whose changes reach the window; this hook could not return them.
        false
    }
}
