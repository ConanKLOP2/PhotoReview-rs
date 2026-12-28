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
//! - A photo with an edit gets it drawn into its thumbnail on a worker, one batch at a time (the cells on screen
//!   first, then the next screen), not while a slider is held. For a cell whose edit this window does not know yet, the
//!   worker looks it up once the thumbnail is there, a few cells a job; the source reads a file once while its size and
//!   write time stay, and hashes it only when an entry has its path or length. The mark and the picture arrive
//!   together. The answers are asked again after a save, in another folder and for another thumbnail of the path.
//!   The copied photos a job finds get their entries in one write after its lookups.
//! - A RAW developed from its sensor data is drawn from the developed picture made in this session. Without one its
//!   cell keeps the preview and says "RAW pending": decoding for every thumbnail costs too much.
//! - The grid of the second window wants cells of its own ([`MainViewModel::want_second_thumbnails`]); everything above
//!   works on the union of both lists, the main window's first.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use pr_core::catalog::types::is_video_path;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::meta::FlagValue;
use pr_core::metadata::{Flag, Label};
use pr_core::sync::CancelToken;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::{LensProfile, RenderScale};
use pr_imaging::pixels::PixelBuffer;

use super::state::{ChangeSet, MainViewModel};
use super::workspace::{WorkspaceEvent, workspace_change};
use crate::coordinators::develop::{EditAnswer, EditLook};
use crate::coordinators::lens_lookup::LensFound;
use crate::coordinators::raw_sensor::BaseValues;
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
/// Cells one job looks up, so that another folder, the current photo and a drag are heeded between jobs.
const LOOKUPS_PER_BATCH: usize = 16;
const LOOKUPS_PER_BATCH_LOW_RESOURCE: usize = 4;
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
    /// Has an edit.
    pub edited: bool,
    /// Developed from sensor data, but the cell still shows the preview.
    pub raw_pending: bool,
    /// The photo is part of a stack.
    pub stack: Option<StackBadge>,
    /// The file is a video.
    pub video: Option<VideoBadge>,
}

/// The place of a photo in its stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackBadge {
    /// The photos of the stack.
    pub count: u16,
    /// Which of them this one is, from 1.
    pub position: u16,
    pub collapsed: bool,
}

/// The cell of a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoBadge {
    /// Its length; `None` while it is not read.
    pub seconds: Option<u32>,
}

/// What the worker did for one cell.
#[derive(Debug, Clone)]
pub struct EditedThumbnail {
    key: String,
    /// [`ThumbnailState::round`] when the job started.
    round: u64,
    /// `None` when the edit was not looked up.
    answer: Option<EditAnswer>,
    /// [`CellEdit::thumb`] of that lookup.
    thumb: Option<i64>,
    drawing: Option<Drawing>,
}

/// A thumbnail with the edit of its photo.
#[derive(Debug, Clone)]
struct Drawing {
    /// The thumbnail it was drawn from.
    source: i64,
    look: EditLook,
    /// The photo could not be read for the lens profile `look` asks for: drawn again once it was.
    lens_missed: bool,
    /// `None` when it could not be drawn: the unedited one is shown.
    pixels: Option<Arc<PixelBuffer>>,
}

/// The edit the thumbnail worker read for one cell.
#[derive(Debug)]
struct CellEdit {
    look: Option<EditLook>,
    /// An older one than [`ThumbnailState::round`] is asked again; its look stays until then.
    round: u64,
    /// Asked again when the list of cells moves.
    unreadable: bool,
    /// The photo has an edit that cannot be used: the cell must not pass for an unedited photo.
    lost: bool,
    /// The loaded thumbnail when it was asked: another one may be of another file at this path.
    thumb: Option<i64>,
}

/// One cell of the job that looks up and draws edits.
struct CellWork {
    key: String,
    path: String,
    /// The thumbnail, or the developed picture of `developed`.
    pixels: Arc<PixelBuffer>,
    developed: Option<BaseValues>,
    profile: Option<Arc<LensProfile>>,
    /// The look this window knows.
    look: Option<EditLook>,
    ask: bool,
    /// The id of the loaded thumbnail.
    thumb: Option<i64>,
    /// `look` is drawn from `pixels` already.
    drawn: bool,
}

#[derive(Default)]
pub(super) struct ThumbnailState {
    factory: Option<ThumbnailFactory>,
    loader: Option<ThumbnailLoader>,
    delay: Option<CellDelay>,
    /// The folder load the loader holds pictures of.
    folder: Option<i64>,
    /// The cells of the main window, and of the next screen.
    main: (Vec<ThumbRequest>, Vec<ThumbRequest>),
    /// The same of the grid of the second window.
    second: (Vec<ThumbRequest>, Vec<ThumbRequest>),
    /// The union of `main` and `second`, which the loader, the badges and the edits work on.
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
    /// By path key; only of the cells on screen and of the next screen.
    edited: HashMap<String, Drawing>,
    edit_running: bool,
    /// By path key.
    stored: HashMap<String, CellEdit>,
    /// Stops the lookups of the running job.
    job: CancelToken,
    /// The cells the running job looks up; a forgotten file leaves it.
    asking: HashSet<String>,
    /// Counts the changes of the stored edits: saves of this window and folders.
    round: u64,
    /// The round in which the source said that no photo has an edit.
    no_edits: Option<u64>,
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
        self.workspace.thumbnails.main = (visible, ahead);
        self.apply_thumbnail_wants();
    }

    /// The same for the grid of the second window; both empty when it is not shown. Its cells are kept beside those of
    /// [`Self::want_thumbnails`], in every layout.
    pub fn want_second_thumbnails(&mut self, visible: Vec<ThumbRequest>, ahead: Vec<ThumbRequest>) {
        if self.is_closed {
            return;
        }
        self.workspace.thumbnails.second = (visible, ahead);
        self.apply_thumbnail_wants();
    }

    /// The grid of the second window is gone: only the cells of the main window are wanted.
    pub(super) fn clear_second_thumbnails(&mut self) {
        let second = &self.workspace.thumbnails.second;
        if !second.0.is_empty() || !second.1.is_empty() {
            self.want_second_thumbnails(Vec::new(), Vec::new());
        }
    }

    /// The grid of the second window has cells.
    pub(super) fn second_cells_shown(&self) -> bool {
        !self.workspace.thumbnails.second.0.is_empty()
    }

    fn apply_thumbnail_wants(&mut self) {
        let state = &self.workspace.thumbnails;
        let (visible, ahead) = union_requests(&state.main, &state.second);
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
            state.stored.retain(|_, cell| !cell.unreadable);
        }
        if other_folder {
            state.round = state.round.wrapping_add(1);
            state.stored.clear();
            state.asking.clear();
            state.job.cancel();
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

    /// The window closes: the running job looks nothing more up.
    pub(super) fn cancel_thumbnail_lookups(&mut self) {
        self.workspace.thumbnails.job.cancel();
    }

    /// The edits in the store changed: the cells are asked again, and keep what they show until then.
    pub(super) fn stored_edits_changed(&mut self) {
        let state = &mut self.workspace.thumbnails;
        state.round = state.round.wrapping_add(1);
    }

    /// The edit the cell of `path` shows: that of this window, or what the thumbnail worker read.
    fn cell_look(&self, path: &str) -> Option<EditLook> {
        // Also a reset made here, over whatever was read before it.
        if let Some(look) = self.presenter.window_look(path) {
            return Some(look).filter(|look| !look.is_neutral());
        }
        self.presenter.edit_of(path).or_else(|| {
            let stored = self.workspace.thumbnails.stored.get(&ignore_case_key(path))?;
            stored.look.clone()
        })
    }

    /// Looks up the edits of the cells this window does not know, and draws the known ones into their thumbnails,
    /// those that changed.
    fn draw_edited_thumbnails(&mut self) {
        let state = &self.workspace.thumbnails;
        // The end of the drag, or of the running batch, comes back here.
        if state.edit_running || self.is_edit_dragging() {
            return;
        }
        let Some(loader) = state.loader.as_ref() else {
            return;
        };
        // Not while the current photo loads: a lookup reads the file.
        let source = self
            .edit
            .source
            .clone()
            .filter(|_| state.no_edits != Some(state.round) && self.current_photo_settled());
        let answers = self.presenter.lens_answers();
        let mut seen = HashSet::new();
        let mut kept = HashSet::new();
        let (mut on_screen, mut ahead) = (Vec::new(), Vec::new());
        let cells = state
            .visible
            .iter()
            .map(|request| (request, true))
            .chain(state.ahead.iter().map(|request| (request, false)));
        for (request, visible) in cells {
            let path = request.path.as_str();
            let key = ignore_case_key(path);
            if !seen.insert(key.clone()) {
                continue;
            }
            let look = self.cell_look(path);
            let thumb = loader.get(path).map(|pixels| pixels.id());
            // Rust-only: a video has no edit, and looking one up would read the file.
            let ask = source.is_some()
                && !is_video_path(path)
                && self.presenter.window_look(path).is_none()
                && self.presenter.edit_of(path).is_none()
                && state.stored.get(&key).is_none_or(|cell| {
                    cell.round != state.round || matches!((cell.thumb, thumb), (Some(then), Some(now)) if then != now)
                });
            if !ask && look.is_none() {
                continue;
            }
            let mut developed = None;
            let mut profile = None;
            let pixels = match look.as_ref().filter(|look| look.raw.is_on()) {
                // Never the preview: it would pass for the developed photo.
                Some(look) => match self.presenter.raw_thumbnail(path, &BaseValues::of(look)) {
                    Some((made, lens)) => {
                        kept.insert(key.clone());
                        developed = Some(BaseValues::of(look));
                        profile = lens;
                        Some(made)
                    }
                    None => loader.get(path).filter(|_| ask),
                },
                None => {
                    if look.is_some() {
                        kept.insert(key.clone());
                    }
                    loader.get(path)
                }
            };
            // A cell is asked once its picture is there, so that the mark comes with it.
            let Some(pixels) = pixels else {
                continue;
            };
            let drawn = look.as_ref().is_some_and(|look| {
                state.edited.get(&key).is_some_and(|drawn| {
                    drawn.look == *look
                        && drawn.source == pixels.id()
                        && !(drawn.lens_missed && answers.is_some_and(|lens| lens.has_answer(&key)))
                })
            });
            if drawn && !ask {
                continue;
            }
            let lane = if visible { &mut on_screen } else { &mut ahead };
            lane.push(CellWork {
                key,
                path: request.path.clone(),
                pixels,
                developed,
                profile,
                look,
                ask,
                thumb,
                drawn,
            });
        }
        let mut work = if on_screen.is_empty() { ahead } else { on_screen };
        // What is known is drawn before anything is read.
        if work.iter().any(|cell| !cell.ask) {
            work.retain(|cell| !cell.ask);
        } else {
            work.truncate(if self.workspace.settings.save_cpu_and_ram {
                LOOKUPS_PER_BATCH_LOW_RESOURCE
            } else {
                LOOKUPS_PER_BATCH
            });
        }
        let state = &mut self.workspace.thumbnails;
        state.edited.retain(|key, _| kept.contains(key));
        // Local adjustments can be large: only the cells on screen and of the next screen hold them.
        state
            .stored
            .retain(|key, cell| seen.contains(key) || cell.look.as_ref().is_none_or(|look| look.locals.is_none()));
        if work.is_empty() {
            return;
        }
        let Some(renderer) = self.presenter.edit_renderer() else {
            return;
        };
        let state = &mut self.workspace.thumbnails;
        state.edit_running = true;
        state.asking = work
            .iter()
            .filter(|cell| cell.ask)
            .map(|cell| cell.key.clone())
            .collect();
        state.job = CancelToken::new();
        let job = state.job.clone();
        let round = state.round;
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
                let mut no_edits = false;
                let mut asked = false;
                let done = work
                    .into_iter()
                    .take_while(|cell| !(cell.ask && job.is_canceled()))
                    .map(|cell| {
                        let CellWork {
                            key,
                            path,
                            pixels,
                            developed,
                            profile,
                            mut look,
                            ask,
                            thumb,
                            mut drawn,
                        } = cell;
                        let answer = match &source {
                            Some(source) if ask && !no_edits => {
                                asked = true;
                                Some(catch_job(|| source.lookup_cell(&path), |_| EditAnswer::Unreadable))
                            }
                            _ => None,
                        };
                        match &answer {
                            Some(EditAnswer::Edit(found)) => {
                                drawn &= look.as_ref() == Some(found);
                                look = Some(found.clone());
                            }
                            Some(EditAnswer::Unchanged) => look = None,
                            Some(EditAnswer::NoEditsAtAll) => {
                                no_edits = true;
                                look = None;
                            }
                            Some(EditAnswer::Unreadable | EditAnswer::Unloadable) | None => {}
                        }
                        // A RAW look found here is drawn by the next batch, from its developed picture.
                        let drawable = look.filter(|look| {
                            !drawn
                                && if look.raw.is_on() {
                                    developed == Some(BaseValues::of(look))
                                } else {
                                    developed.is_none()
                                }
                        });
                        let drawing = drawable.map(|look| {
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
                            Drawing {
                                source: pixels.id(),
                                look,
                                lens_missed,
                                pixels: drawn,
                            }
                        });
                        EditedThumbnail {
                            key,
                            round,
                            answer,
                            thumb,
                            drawing,
                        }
                    })
                    .collect();
                // One write for all the copies the lookups found, also those of a job that was stopped.
                if let Some(source) = source.as_ref().filter(|_| asked) {
                    catch_job(|| source.store_copies(), |_| ());
                }
                send(WorkspaceEvent::EditedThumbnails(done));
            }),
        );
    }

    pub(super) fn handle_edited_thumbnails(&mut self, done: Vec<EditedThumbnail>) -> ChangeSet {
        let state = &mut self.workspace.thumbnails;
        state.edit_running = false;
        let asking = std::mem::take(&mut state.asking);
        if self.is_closed {
            return ChangeSet::default();
        }
        for EditedThumbnail {
            key,
            round,
            answer,
            thumb,
            drawing,
        } in done
        {
            // An answer read before a save, or of a file that is gone since, is dropped.
            match answer.filter(|_| round == state.round && asking.contains(&key)) {
                Some(EditAnswer::NoEditsAtAll) => {
                    state.no_edits = Some(round);
                    state.stored.clear();
                }
                Some(answer) => {
                    let unreadable = matches!(answer, EditAnswer::Unreadable | EditAnswer::Unloadable);
                    let lost = matches!(answer, EditAnswer::Unloadable);
                    let look = match answer {
                        EditAnswer::Edit(look) => Some(look),
                        EditAnswer::Unreadable | EditAnswer::Unloadable => {
                            state.stored.remove(&key).and_then(|cell| cell.look)
                        }
                        EditAnswer::Unchanged | EditAnswer::NoEditsAtAll => None,
                    };
                    let cell = CellEdit {
                        look,
                        round,
                        unreadable,
                        lost,
                        thumb,
                    };
                    state.stored.insert(key.clone(), cell);
                }
                None => {}
            }
            if let Some(drawing) = drawing {
                state.edited.insert(key, drawing);
            }
        }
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

    /// The thumbnail in RAM of the photo at `path`, with its edit. The last drawn one stays until a
    /// changed edit is drawn.
    pub fn thumbnail_of(&self, path: &str) -> Option<Arc<PixelBuffer>> {
        let state = &self.workspace.thumbnails;
        let pixels = state.loader.as_ref()?.get(path)?;
        let Some(look) = self.cell_look(path) else {
            return Some(pixels);
        };
        if look.raw.is_on() && self.presenter.raw_thumbnail(path, &BaseValues::of(&look)).is_none() {
            return Some(pixels);
        }
        let drawn = state.edited.get(&ignore_case_key(path));
        Some(drawn.and_then(|drawn| drawn.pixels.clone()).unwrap_or(pixels))
    }

    /// What the cell of `path` shows besides the picture.
    pub fn photo_badge(&self, path: &str) -> PhotoBadge {
        let look = self.cell_look(path);
        let mut badge = PhotoBadge {
            quick: self.quick_holds(path),
            marked: self.survey_marks.contains(path),
            edited: look.is_some()
                || self
                    .workspace
                    .thumbnails
                    .stored
                    .get(&ignore_case_key(path))
                    .is_some_and(|cell| cell.lost),
            raw_pending: look.is_some_and(|look| {
                look.raw.is_on() && self.presenter.raw_thumbnail(path, &BaseValues::of(&look)).is_none()
            }),
            stack: self.stack_badge(path),
            video: self.video_badge(path),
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
        let state = &self.workspace.thumbnails;
        self.workspace_layout_on() && !state.visible.is_empty() && !state.main.0.is_empty()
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
        let key = ignore_case_key(path);
        let state = &mut self.workspace.thumbnails;
        state.edited.remove(&key);
        state.stored.remove(&key);
        state.asking.remove(&key);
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

/// Both lists, `main` first: each photo once and nothing ahead that is on screen. Without second cells `main` stays as
/// it is.
fn union_requests(
    main: &(Vec<ThumbRequest>, Vec<ThumbRequest>),
    second: &(Vec<ThumbRequest>, Vec<ThumbRequest>),
) -> (Vec<ThumbRequest>, Vec<ThumbRequest>) {
    if second.0.is_empty() && second.1.is_empty() {
        return main.clone();
    }
    let mut seen = HashSet::new();
    let mut once = |first: &[ThumbRequest], then: &[ThumbRequest]| -> Vec<ThumbRequest> {
        first
            .iter()
            .chain(then)
            .filter(|request| seen.insert(ignore_case_key(&request.path)))
            .cloned()
            .collect()
    };
    let visible = once(&main.0, &second.0);
    let ahead = once(&main.1, &second.1);
    (visible, ahead)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests(paths: &[&str]) -> Vec<ThumbRequest> {
        paths
            .iter()
            .map(|path| ThumbRequest {
                path: (*path).to_owned(),
                stat: None,
            })
            .collect()
    }

    #[test]
    fn the_union_lists_each_photo_once_with_the_main_cells_first() {
        let main = (requests(&["b", "a"]), requests(&["c", "d"]));
        let second = (requests(&["A", "c", "e"]), requests(&["d", "B", "f"]));
        let (visible, ahead) = union_requests(&main, &second);
        assert_eq!(visible, requests(&["b", "a", "c", "e"]));
        assert_eq!(ahead, requests(&["d", "f"]));
    }

    #[test]
    fn without_second_cells_the_main_requests_stay_as_they_are() {
        let main = (requests(&["a", "a"]), requests(&["a"]));
        assert_eq!(union_requests(&main, &(Vec::new(), Vec::new())), main);
    }
}
