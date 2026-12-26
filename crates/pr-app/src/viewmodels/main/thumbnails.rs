//! Rust-only, no C# counterpart (`docs/WORKSPACE-PLAN.md` section 1.8, step W7): the thumbnails and badges of the
//! workspace cells (filmstrip, later the grid). The shell tells which cells are on screen
//! ([`MainViewModel::want_thumbnails`]) after each change; nothing is loaded before that, so the Classic layout starts
//! no work.
//!
//! - The loader is made on the first non-empty list. It is paused until the current photo is on screen or has failed,
//!   emptied by another folder load, and forgets a file that was renamed, moved, removed or brought back.
//! - A transient failure ([`Loaded::Later`](crate::coordinators::thumbnail_loader::Loaded::Later)) is asked again after
//!   a wait, at most [`LATER_RETRIES`] times for one list of cells, so a still window has no empty cells and no loop.
//! - Badges (stars, flag, label) are read on their own lane of the metadata index once the list of cells has rested for
//!   [`BADGE_REST`]; nothing is read with rating off.
//! - A photo with an edit this window knows (made here, or read when the photo was shown) gets it drawn into its
//!   thumbnail on a worker, one batch at a time, not while a slider is held. An edit stored earlier and not read yet is
//!   not shown: nothing is read for it.
//! - A RAW developed from its sensor data is drawn from the developed picture made in this session. Without one its
//!   cell keeps the preview and says "RAW pending": decoding for every thumbnail costs too much.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::meta::FlagValue;
use pr_core::metadata::{Flag, Label};
use pr_core::sync::CancelToken;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::pixels::PixelBuffer;

use super::state::{ChangeSet, MainViewModel};
use super::workspace::{WorkspaceEvent, workspace_change};
use crate::coordinators::develop::EditLook;
use crate::coordinators::lens_lookup::LensFound;
use crate::coordinators::thumbnail_loader::{ThumbEvent, ThumbRequest, ThumbnailLoader};
use crate::coordinators::zoom_detail::catch_job;

/// Retries of a transient failure for one list of cells.
pub const LATER_RETRIES: u8 = 3;
/// The wait before such a retry.
const LATER_DELAY: Duration = Duration::from_millis(500);
/// How long the cells must stay the same before their badges are read.
const BADGE_REST: Duration = Duration::from_millis(150);
/// How long the selection must rest after a row or page step of the grid before the preload follows it.
const SELECTION_REST: Duration = Duration::from_millis(150);
/// Thread name of the waits.
const DELAY_THREAD: &str = "PhotoReview.ThumbnailWait";
/// Thread name of the job that draws edits into thumbnails.
const EDIT_THREAD: &str = "PhotoReview.ThumbnailEdit";

/// Called by the loader's workers with each answer.
pub type ThumbnailReport = Box<dyn Fn(ThumbEvent) + Send + Sync>;
/// Makes the loader of this window; `None` when it cannot be made (the cells stay without pictures).
pub type ThumbnailFactory = Box<dyn FnOnce(ThumbnailReport) -> Option<ThumbnailLoader>>;
/// Blocks a worker for a while (tests pass one that returns at once).
pub type CellDelay = Arc<dyn Fn(Duration) + Send + Sync>;

/// A wait that ended. `generation`: the list of cells it was started for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbnailDelay {
    Retry {
        generation: u64,
    },
    BadgesRested {
        generation: u64,
    },
    /// `generation`: the row step the wait was started for.
    SelectionRested {
        generation: u64,
    },
}

/// The badge of one cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoBadge {
    /// 0 = unrated.
    pub stars: u8,
    pub flag: Option<Flag>,
    pub label: Option<Label>,
    /// In the Quick Collection.
    pub quick: bool,
    /// Marked for a survey.
    pub marked: bool,
    /// Has an edit this window knows.
    pub edited: bool,
    /// Developed from sensor data, but the cell still shows the preview.
    pub raw_pending: bool,
}

/// A thumbnail with the edit of its photo.
#[derive(Debug, Clone)]
pub struct EditedThumbnail {
    key: String,
    /// The thumbnail it was drawn from.
    source: i64,
    look: EditLook,
    /// The photo could not be read for the lens profile `look` asks for: drawn again once it was.
    lens_missed: bool,
    /// `None` when it could not be drawn: the unedited one is shown.
    pixels: Option<Arc<PixelBuffer>>,
}

#[derive(Default)]
pub(super) struct ThumbnailState {
    factory: Option<ThumbnailFactory>,
    loader: Option<ThumbnailLoader>,
    delay: Option<CellDelay>,
    /// The folder load the loader holds pictures of.
    folder: Option<i64>,
    visible: Vec<ThumbRequest>,
    ahead: Vec<ThumbRequest>,
    /// Counts the changes of `visible`.
    generation: u64,
    /// The generation that has rested long enough for its badges.
    rested: Option<u64>,
    rest_pending: bool,
    retry_pending: bool,
    /// A transient failure arrived while a wait was running: it may belong to a list that wait was not started for.
    retry_owed: bool,
    retries: u8,
    /// Counts the row and page steps of the grid.
    step_generation: u64,
    step_wait: bool,
    /// The current photo the preload was last followed to.
    previews_at: Option<i32>,
    /// By path key; only of the cells on screen.
    edited: HashMap<String, EditedThumbnail>,
    edit_running: bool,
}

impl MainViewModel {
    /// Connects the thumbnails. Once, before the first photo; the factory runs when a cell is first on screen.
    pub fn set_thumbnails(&mut self, factory: ThumbnailFactory) {
        self.workspace.thumbnails.factory = Some(factory);
    }

    /// Test seam: the waits of the cells.
    #[doc(hidden)]
    pub fn set_thumbnail_delay(&mut self, delay: CellDelay) {
        self.workspace.thumbnails.delay = Some(delay);
    }

    /// The cells on screen (`visible`) and the next screen (`ahead`); both empty when no cells are shown. Call after
    /// every change that could move them.
    pub fn want_thumbnails(&mut self, visible: Vec<ThumbRequest>, ahead: Vec<ThumbRequest>) {
        if self.is_closed {
            return;
        }
        let none = visible.is_empty() && ahead.is_empty();
        if self.workspace.thumbnails.loader.is_none() {
            if none {
                return;
            }
            let Some(factory) = self.workspace.thumbnails.factory.take() else {
                return;
            };
            let send = self.panel_sender();
            self.workspace.thumbnails.loader = factory(Box::new(move |event| send(WorkspaceEvent::Thumbnail(event))));
        }
        let folder = self.folder_load_epoch;
        let paused = !self.current_photo_settled();
        let current = self.catalog.current_index();
        let state = &mut self.workspace.thumbnails;
        let other_folder = state.folder != Some(folder);
        state.folder = Some(folder);
        if other_folder || state.visible != visible {
            state.generation = state.generation.wrapping_add(1);
            state.rested = None;
            state.retry_owed = false;
            state.retries = 0;
        }
        state.visible = visible;
        state.ahead = ahead;
        if let Some(loader) = state.loader.as_mut() {
            if other_folder {
                loader.reset();
            }
            if state.previews_at.replace(current) != Some(current) {
                loader.previews_moved();
            }
            if paused {
                loader.set_paused(true);
            }
            loader.want(&state.visible, &state.ahead);
            if !paused {
                loader.set_paused(false);
            }
        }
        self.read_badges();
        self.draw_edited_thumbnails();
    }

    /// Draws the known edits of the cells on screen into their thumbnails, those that changed.
    fn draw_edited_thumbnails(&mut self) {
        let state = &self.workspace.thumbnails;
        // The end of the drag, or of the running batch, comes back here.
        if state.edit_running || self.is_edit_dragging() {
            return;
        }
        let Some(loader) = state.loader.as_ref() else {
            return;
        };
        let mut shown = HashMap::new();
        // Of the developed RAW photos that have one; the looks kept and compared are those of the recipes.
        let mut profiles = HashMap::new();
        for request in &state.visible {
            if let Some(look) = self.presenter.edit_of(&request.path) {
                let pixels = if look.raw.is_on() {
                    // Never the preview: it would pass for the developed photo.
                    let Some((made, profile)) = self.presenter.raw_thumbnail(&request.path, &look.raw) else {
                        continue;
                    };
                    if let Some(profile) = profile {
                        profiles.insert(ignore_case_key(&request.path), profile);
                    }
                    Some(made)
                } else {
                    loader.get(&request.path)
                };
                shown.insert(ignore_case_key(&request.path), (look, pixels, request.path.clone()));
            }
        }
        self.workspace
            .thumbnails
            .edited
            .retain(|key, _| shown.contains_key(key));
        let edited = &self.workspace.thumbnails.edited;
        let answers = self.presenter.lens_answers();
        let work: Vec<(String, EditLook, Arc<PixelBuffer>, String)> = shown
            .into_iter()
            .filter_map(|(key, (look, pixels, path))| Some((key, look, pixels?, path)))
            .filter(|(key, look, pixels, _)| {
                edited.get(key).is_none_or(|drawn| {
                    drawn.look != *look
                        || drawn.source != pixels.id()
                        || (drawn.lens_missed && answers.is_some_and(|lens| lens.has_answer(key)))
                })
            })
            .collect();
        if work.is_empty() {
            return;
        }
        let Some(renderer) = self.presenter.edit_renderer() else {
            return;
        };
        self.workspace.thumbnails.edit_running = true;
        let lens = self.presenter.lens_answers().cloned();
        let send = self.panel_sender();
        self.runner.run(
            EDIT_THREAD,
            Box::new(move || {
                let draw = |pixels: &Arc<PixelBuffer>, look: &EditLook| {
                    let base = PlatformImage::Pixels(Arc::clone(pixels));
                    let image = renderer(&base, look, RenderScale::OFF, &CancelToken::none())
                        .ok()
                        .flatten()?;
                    image.as_pixels().cloned()
                };
                let drawn = work
                    .into_iter()
                    .map(|(key, look, pixels, path)| {
                        let profile = profiles.get(&key).cloned();
                        let found = lens
                            .as_ref()
                            .filter(|_| look.asks_database())
                            .map(|lens| lens.find(&path, &key));
                        let lens_missed = found.as_ref().is_some_and(LensFound::is_unreadable);
                        let database = found.and_then(|found| found.profile());
                        let profiled = (profile.is_some() || database.is_some()).then(|| EditLook {
                            profile,
                            database,
                            ..look.clone()
                        });
                        let drawn = catch_job(|| draw(&pixels, profiled.as_ref().unwrap_or(&look)), |_| None);
                        EditedThumbnail {
                            key,
                            source: pixels.id(),
                            look,
                            lens_missed,
                            pixels: drawn,
                        }
                    })
                    .collect();
                send(WorkspaceEvent::EditedThumbnails(drawn));
            }),
        );
    }

    pub(super) fn handle_edited_thumbnails(&mut self, drawn: Vec<EditedThumbnail>) -> ChangeSet {
        let state = &mut self.workspace.thumbnails;
        state.edit_running = false;
        if self.is_closed {
            return ChangeSet::default();
        }
        state
            .edited
            .extend(drawn.into_iter().map(|thumbnail| (thumbnail.key.clone(), thumbnail)));
        // These jobs may have read the photo that the render on screen could not.
        self.presenter.redo_missed_lens();
        // The refresh that follows draws what changed meanwhile.
        workspace_change()
    }

    /// A row or page step of the grid jumps over photos: its preload would be thrown away by the next one, so it
    /// waits until the selection rests (`docs/WORKSPACE-PLAN.md`, W8).
    pub(super) fn rest_preload_for_row_step(&mut self) {
        self.presenter.hold_preload_kick();
        let state = &mut self.workspace.thumbnails;
        state.step_generation = state.step_generation.wrapping_add(1);
        if !state.step_wait {
            state.step_wait = true;
            let generation = state.step_generation;
            self.start_cell_wait(SELECTION_REST, ThumbnailDelay::SelectionRested { generation });
        }
    }

    /// The thumbnail in RAM of the photo at `path`, with the edit this window knows. The last drawn one stays until a
    /// changed edit is drawn.
    pub fn thumbnail_of(&self, path: &str) -> Option<Arc<PixelBuffer>> {
        let state = &self.workspace.thumbnails;
        let pixels = state.loader.as_ref()?.get(path)?;
        let Some(look) = self.presenter.edit_of(path) else {
            return Some(pixels);
        };
        if look.raw.is_on() && self.presenter.raw_thumbnail(path, &look.raw).is_none() {
            return Some(pixels);
        }
        let drawn = state.edited.get(&ignore_case_key(path));
        Some(drawn.and_then(|drawn| drawn.pixels.clone()).unwrap_or(pixels))
    }

    /// What the cell of `path` shows besides the picture.
    pub fn photo_badge(&self, path: &str) -> PhotoBadge {
        let look = self.presenter.edit_of(path);
        let mut badge = PhotoBadge {
            quick: self.quick_holds(path),
            marked: self.survey_marks.contains(path),
            edited: look.is_some(),
            raw_pending: look
                .is_some_and(|look| look.raw.is_on() && self.presenter.raw_thumbnail(path, &look.raw).is_none()),
            ..PhotoBadge::default()
        };
        if !self.rating_enabled() {
            return badge;
        }
        if let Some((values, label)) = self.library.badge_values(path) {
            badge.stars = values.rating.value();
            badge.flag = match values.flag {
                FlagValue::Pick => Some(Flag::Picked),
                FlagValue::Reject => Some(Flag::Rejected),
                FlagValue::Unflagged | FlagValue::Unknown => None,
            };
            badge.label = label;
        } else {
            let values = self.metadata_value(path);
            badge.stars = values.rating.map_or(0, pr_core::metadata::Rating::stars);
            badge.flag = values.flag.filter(|flag| *flag != Flag::Unflagged);
            badge.label = values.label;
        }
        badge
    }

    /// A command on the photo at `path` of folder load `folder_epoch` would act on it now.
    pub fn is_action_target(&self, path: &str, folder_epoch: i64) -> bool {
        folder_epoch == self.folder_load_epoch
            && self.action_source().is_some_and(|source| eq_ignore_case(&source, path))
    }

    /// Keys still wait to run.
    pub fn has_parked_keys(&self) -> bool {
        !self.deferred.is_empty()
    }

    /// Cells are on screen.
    pub(super) fn workspace_cells_shown(&self) -> bool {
        self.workspace_layout_on() && !self.workspace.thumbnails.visible.is_empty()
    }

    /// One of the cells on screen shows `photo`.
    pub(super) fn is_cell_on_screen(&self, photo: &str) -> bool {
        let visible = &self.workspace.thumbnails.visible;
        visible.iter().any(|request| eq_ignore_case(&request.path, photo))
    }

    pub(super) fn forget_thumbnail(&mut self, path: &str) {
        if let Some(loader) = self.workspace.thumbnails.loader.as_mut() {
            loader.forget(path);
        }
        self.workspace.thumbnails.edited.remove(&ignore_case_key(path));
    }

    /// Files were renamed or brought back: neither name keeps its picture.
    pub(super) fn forget_thumbnails(&mut self, renames: &PathKeyMap) {
        for (old, new) in renames.iter() {
            self.forget_thumbnail(old);
            self.forget_thumbnail(new);
        }
    }

    /// The photo on screen is the current one, or it cannot be shown: thumbnails may load.
    fn current_photo_settled(&self) -> bool {
        // The current path is set before the stat and the decode, so it alone does not say the photo is on screen.
        if self.presenter.is_current_photo_loading() {
            return false;
        }
        if self.presenter.multi_view_visible() || self.presenter.status_is_error() {
            return true;
        }
        let index = self.catalog.current_index();
        index >= 0
            && self
                .presenter
                .current_presented_path()
                .is_some_and(|path| self.catalog.index_of(path) == index)
    }

    /// Asks for the badges of a rested list, or starts the wait for it to rest.
    pub(super) fn read_badges(&mut self) {
        if !self.rating_enabled() || self.workspace.thumbnails.visible.is_empty() {
            return;
        }
        let state = &mut self.workspace.thumbnails;
        if state.rested == Some(state.generation) {
            self.library
                .request_badges(state.visible.iter().map(|request| request.path.as_str()));
        } else if !state.rest_pending {
            state.rest_pending = true;
            let generation = state.generation;
            self.start_cell_wait(BADGE_REST, ThumbnailDelay::BadgesRested { generation });
        }
    }

    fn start_cell_wait(&self, time: Duration, event: ThumbnailDelay) {
        let delay = self
            .workspace
            .thumbnails
            .delay
            .clone()
            .unwrap_or_else(|| Arc::new(std::thread::sleep) as CellDelay);
        let send = self.panel_sender();
        self.runner.run(
            DELAY_THREAD,
            Box::new(move || {
                delay(time);
                send(WorkspaceEvent::ThumbnailDelay(event));
            }),
        );
    }

    pub(super) fn handle_thumbnail(&mut self, event: ThumbEvent) -> ChangeSet {
        let later = event.is_later();
        let state = &mut self.workspace.thumbnails;
        // Read-ahead changes nothing on screen: a refresh for it would also ask again for what its stores evicted.
        let on_screen = state.loader.as_ref().is_some_and(|loader| loader.is_on_screen(&event));
        let stored = state.loader.as_mut().is_some_and(|loader| loader.complete(event));
        if later && !self.is_closed {
            self.retry_later();
        }
        ChangeSet {
            thumbnails: stored && on_screen,
            ..ChangeSet::default()
        }
    }

    /// Starts the wait before a transient failure is asked again, or notes that one is owed after the running wait.
    fn retry_later(&mut self) {
        let state = &mut self.workspace.thumbnails;
        if state.retry_pending {
            state.retry_owed = true;
        } else if state.retries < LATER_RETRIES {
            state.retry_pending = true;
            let generation = state.generation;
            self.start_cell_wait(LATER_DELAY, ThumbnailDelay::Retry { generation });
        }
    }

    pub(super) fn handle_thumbnail_delay(&mut self, event: ThumbnailDelay) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        let state = &mut self.workspace.thumbnails;
        match event {
            ThumbnailDelay::Retry { generation } => {
                state.retry_pending = false;
                let owed = std::mem::take(&mut state.retry_owed);
                if generation == state.generation {
                    state.retries = state.retries.saturating_add(1);
                    if let Some(loader) = state.loader.as_mut() {
                        loader.want(&state.visible, &state.ahead);
                    }
                } else if owed {
                    // The wait was for a list that is gone: the one on screen gets its own.
                    self.retry_later();
                }
            }
            ThumbnailDelay::BadgesRested { generation } => {
                state.rest_pending = false;
                if generation == state.generation {
                    state.rested = Some(generation);
                }
                // A list that moved meanwhile waits once more.
                self.read_badges();
            }
            ThumbnailDelay::SelectionRested { generation } => {
                state.step_wait = false;
                if generation == state.step_generation {
                    self.with_presenter(|presenter, env| presenter.release_preload_kick(env));
                } else {
                    // Stepped on meanwhile: one more wait.
                    state.step_wait = true;
                    let generation = state.step_generation;
                    self.start_cell_wait(SELECTION_REST, ThumbnailDelay::SelectionRested { generation });
                }
            }
        }
        ChangeSet::default()
    }
}
