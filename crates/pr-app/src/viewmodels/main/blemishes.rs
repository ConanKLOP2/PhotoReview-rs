//! Rust-only, no C# counterpart: "Find blemishes" of the spot tool. A worker proposes places on the part of the photo on
//! screen, the user leaves out what is not to go, and one click heals the chosen ones as one history step.
//!
//! The proposals belong to the edit session and are no part of any recipe: they are never stored and make no history
//! step. A search or a heal whose proposals are gone is dropped.

use std::sync::Arc;

use pr_core::edit::local::{LOCALS_SCALE, Locals, MAX_SPOTS, Point, SPOT_RADIUS_MAX, SPOT_RADIUS_MIN, Spot, SpotMode};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::blemish::{Blemish, find_blemishes};
use pr_imaging::develop::render::healed_base;
use pr_imaging::develop::spot::{SpotPoint, find_source_avoiding};
use pr_imaging::pixels::PixelBuffer;

use super::edit::{EditEvent, Gesture, Held};
use super::masks::with_locals;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::primitives::{PointD, RectD, SizeD};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::misc::app_log::AppLog;
use crate::workspace::panels::mask_overlay::{shown_spot_points, spot_covers, spot_point};

/// Thread names of the two jobs.
const SEARCH_THREAD: &str = "PhotoReviewRs.BlemishSearch";
const HEAL_THREAD: &str = "PhotoReviewRs.BlemishHeal";
/// The long side from which a picture smaller than the photo is still searched: the finder reduces to this anyway.
const SEARCH_SIDE: i32 = 3000;
/// The feather of a spot that heals a proposal.
const HEAL_FEATHER: i32 = 50;
/// The sensitivity a window starts with.
pub const SENSITIVITY_DEFAULT: u8 = 40;

/// The part of the shown photo that is on screen, in 1/[`LOCALS_SCALE`] of its width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisiblePart {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Default for VisiblePart {
    fn default() -> Self {
        Self {
            left: 0,
            top: 0,
            right: LOCALS_SCALE,
            bottom: LOCALS_SCALE,
        }
    }
}

impl VisiblePart {
    /// Of the `photo`, in viewport coordinates, in a viewport of `extent`; all of it while either is unknown.
    pub fn of(photo: RectD, extent: SizeD) -> Self {
        let sides = [photo.width, photo.height, extent.width, extent.height];
        if !sides.iter().all(|side| side.is_finite() && *side > 0.0) {
            return Self::default();
        }
        let along = |origin: f64, length: f64, room: f64| {
            // Clamped to the photo first, so the cast is exact (a NaN becomes 0).
            let part =
                |edge: f64| (((edge - origin) / length).clamp(0.0, 1.0) * f64::from(LOCALS_SCALE)).round() as i32;
            (part(0.0), part(room))
        };
        let (left, right) = along(photo.x, photo.width, extent.width);
        let (top, bottom) = along(photo.y, photo.height, extent.height);
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The fraction `at` of the shown photo lies in the part.
    fn holds(self, at: PointD) -> bool {
        let within = |value: f64, low: i32, high: i32| {
            (f64::from(low)..=f64::from(high)).contains(&(value * f64::from(LOCALS_SCALE)))
        };
        within(at.x, self.left, self.right) && within(at.y, self.top, self.bottom)
    }
}

/// What the finder is asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct BlemishRequest {
    /// Two opposite corners on the upright photo.
    pub area: (SpotPoint, SpotPoint),
    pub sensitivity: u8,
    /// The discs of the spots already there.
    pub avoid: Vec<(SpotPoint, i32)>,
}

/// Proposes places on the unedited picture with the removals and spots of the look applied; `None` when it cannot be
/// searched. Runs on a worker.
pub type BlemishFinder =
    Arc<dyn Fn(&PlatformImage, &EditLook, &BlemishRequest, &CancelToken) -> Option<Vec<Blemish>> + Send + Sync>;

/// A source for each target (centre and radius), none of which may lie on a disc of the second list; `None` when the
/// picture cannot be searched. Runs on a worker.
pub type BlemishSources = Arc<
    dyn Fn(&PlatformImage, &EditLook, &[(Point, i32)], &[(SpotPoint, i32)], &CancelToken) -> Option<Vec<Option<Point>>>
        + Send
        + Sync,
>;

/// The picture of `pixels` with the removals and spots of `look`; `None` when they cannot be applied.
fn healed(pixels: &Arc<PixelBuffer>, look: &EditLook, cancel: &CancelToken) -> Option<Arc<PixelBuffer>> {
    match healed_base(pixels, look, cancel) {
        Ok(healed) => Some(healed.unwrap_or_else(|| Arc::clone(pixels))),
        Err(error) => {
            if !cancel.is_canceled() {
                AppLog::global().error("The spots could not be applied for a blemish search", Some(&error));
            }
            None
        }
    }
}

/// The production [`BlemishFinder`]. An image without pixels cannot be searched.
pub fn find_blemish_places(
    base: &PlatformImage,
    look: &EditLook,
    request: &BlemishRequest,
    cancel: &CancelToken,
) -> Option<Vec<Blemish>> {
    let image = healed(base.as_pixels()?, look, cancel)?;
    match find_blemishes(&image, request.area, request.sensitivity, &request.avoid, true, cancel) {
        Ok(found) => Some(found),
        Err(error) => {
            if !cancel.is_canceled() {
                AppLog::global().error("Blemishes could not be searched", Some(&error));
            }
            None
        }
    }
}

/// The production [`BlemishSources`].
pub fn find_blemish_sources(
    base: &PlatformImage,
    look: &EditLook,
    targets: &[(Point, i32)],
    avoid: &[(SpotPoint, i32)],
    cancel: &CancelToken,
) -> Option<Vec<Option<Point>>> {
    let image = healed(base.as_pixels()?, look, cancel)?;
    let mut sources = Vec::with_capacity(targets.len());
    for &(target, radius) in targets {
        if cancel.is_canceled() {
            return None;
        }
        let target = SpotPoint {
            x: target.x,
            y: target.y,
        };
        match find_source_avoiding(&image, target, radius, avoid) {
            Ok(source) => sources.push(source.map(|source| Point {
                x: source.x,
                y: source.y,
            })),
            Err(error) => {
                AppLog::global().error("A source for a spot could not be searched", Some(&error));
                return None;
            }
        }
    }
    Some(sources)
}

/// One proposed place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlemishProposal {
    pub center: Point,
    /// As [`Spot::radius`].
    pub radius: i32,
    /// It is healed by the next "Heal".
    pub chosen: bool,
    pub maybe_mole: bool,
}

/// What the panel shows of the search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BlemishView {
    #[default]
    Idle,
    Searching,
    /// The sources of the chosen places are searched.
    Healing,
    Proposals {
        chosen: usize,
        /// A possible mole is not chosen.
        moles: bool,
    },
}

/// A running job. Dropping it stops it.
#[derive(Debug)]
pub(super) struct Job {
    id: u64,
    cancel: CancelToken,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The running heal and the targets it was asked for.
#[derive(Debug)]
pub(super) struct Healing {
    job: Job,
    targets: Vec<(Point, i32)>,
}

/// The search of an edit session.
#[derive(Debug, Default)]
pub(super) enum Blemishes {
    #[default]
    Idle,
    /// The search of this part starts when the full picture is there.
    Waiting(VisiblePart),
    Searching(Job),
    /// `places` is not empty, strongest first.
    Found {
        places: Vec<BlemishProposal>,
        healing: Option<Healing>,
    },
}

/// A preview smaller than the photo and than what is searched.
fn is_too_small(base: &PlatformImage, upright: (i32, i32)) -> bool {
    base.as_pixels().is_some_and(|pixels| {
        let long = pixels.width().max(pixels.height());
        long < SEARCH_SIDE && long < upright.0.max(upright.1)
    })
}

fn disc(center: Point, radius: i32) -> (SpotPoint, i32) {
    (
        SpotPoint {
            x: center.x,
            y: center.y,
        },
        radius,
    )
}

impl MainViewModel {
    /// What the panel shows of the search.
    pub fn blemish_view(&self) -> BlemishView {
        match self.edit.session.as_ref().map(|session| &session.blemishes) {
            None | Some(Blemishes::Idle) => BlemishView::Idle,
            Some(Blemishes::Waiting(_) | Blemishes::Searching(_)) => BlemishView::Searching,
            Some(Blemishes::Found { healing: Some(_), .. }) => BlemishView::Healing,
            Some(Blemishes::Found { places, .. }) => BlemishView::Proposals {
                chosen: places.iter().filter(|place| place.chosen).count(),
                moles: places.iter().any(|place| place.maybe_mole && !place.chosen),
            },
        }
    }

    /// The proposed places; empty without a search that found some.
    pub fn blemish_proposals(&self) -> &[BlemishProposal] {
        match self.edit.session.as_ref().map(|session| &session.blemishes) {
            Some(Blemishes::Found { places, .. }) => places,
            _ => &[],
        }
    }

    /// The sensitivity of the next search, `0..=100`.
    pub fn blemish_sensitivity(&self) -> u8 {
        self.edit.blemish_sensitivity
    }

    /// Test seam: replaces the finder of blemishes.
    pub fn set_blemish_finder(&mut self, finder: BlemishFinder) {
        self.edit.blemish_finder = finder;
    }

    /// Test seam: replaces the search for the sources of the chosen places.
    pub fn set_blemish_sources(&mut self, sources: BlemishSources) {
        self.edit.blemish_sources = sources;
    }

    fn takes_blemish_commands(&self, photo: &str, folder_epoch: i64) -> bool {
        self.takes_mask_commands(photo, folder_epoch) && self.is_spotting() && !self.close_deferred.get()
    }

    /// Searches the `visible` part of the photo on a worker. A search or proposals there are gone first.
    pub fn find_blemishes(&mut self, photo: &str, folder_epoch: i64, visible: VisiblePart) -> ChangeSet {
        if !self.takes_blemish_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let mut result = self.interrupt_drag();
        self.drop_blemishes();
        // A small preview hides what is looked for.
        result.merge(self.require_full_picture());
        result.merge(self.crop_changed());
        let (Some((look, upright)), Some(base)) = (self.mask_frame(), self.presenter.unedited_image()) else {
            return result;
        };
        if is_too_small(&base, upright) {
            // A photo developed from its sensor data has no larger picture to wait for.
            if self.edit_recipe().is_none_or(|recipe| recipe.raw.is_on()) {
                result.merge(self.blemish_status(WorkspaceText::BlemishNotFull));
            } else if let Some(session) = self.edit.session.as_mut() {
                session.blemishes = Blemishes::Waiting(visible);
            }
            return result;
        }
        let part = |value: i32| f64::from(value) / f64::from(LOCALS_SCALE);
        // With the middles of the sides: a lens bends them beyond the corners.
        let middle = ((visible.left + visible.right) / 2, (visible.top + visible.bottom) / 2);
        let corners = [
            (visible.left, visible.top),
            (middle.0, visible.top),
            (visible.right, visible.top),
            (visible.left, middle.1),
            (visible.right, middle.1),
            (visible.left, visible.bottom),
            (middle.0, visible.bottom),
            (visible.right, visible.bottom),
        ]
        .map(|(x, y)| {
            let at = PointD { x: part(x), y: part(y) };
            spot_point(&look, upright, at)
        });
        let (mut low, mut high) = (corners[0], corners[0]);
        for corner in corners {
            low = Point {
                x: low.x.min(corner.x),
                y: low.y.min(corner.y),
            };
            high = Point {
                x: high.x.max(corner.x),
                y: high.y.max(corner.y),
            };
        }
        let spots = self.spots().into_iter().map(|spot| disc(spot.target, spot.radius));
        let pending = self
            .pending_spots()
            .into_iter()
            .map(|(target, radius)| disc(target, radius));
        let request = BlemishRequest {
            area: (SpotPoint { x: low.x, y: low.y }, SpotPoint { x: high.x, y: high.y }),
            sensitivity: self.edit.blemish_sensitivity,
            avoid: spots.chain(pending).collect(),
        };
        let id = self.edit.take_id();
        let cancel = CancelToken::new();
        let Some(session) = self.edit.session.as_mut() else {
            return result;
        };
        session.blemishes = Blemishes::Searching(Job {
            id,
            cancel: cancel.clone(),
        });
        let finder = Arc::clone(&self.edit.blemish_finder);
        let reader = self.presenter.develop_planes().reader();
        let inbox = self.inbox.clone();
        self.runner.run(
            SEARCH_THREAD,
            Box::new(move || {
                let found = catch_job(
                    || -> Option<Vec<Blemish>> {
                        let mut found = reader.run(|| finder(&base, &look, &request, &cancel))?;
                        // The area is the box around the part on screen: larger than it on a straightened photo.
                        let shown = shown_spot_points(&look, upright);
                        found.retain(|blemish| {
                            visible.holds(shown(Point {
                                x: blemish.center.x,
                                y: blemish.center.y,
                            }))
                        });
                        Some(found)
                    },
                    |text| {
                        AppLog::global().error(&format!("The blemish search panicked: {text}"), None);
                        None
                    },
                );
                inbox.send(MainEvent::Edit(EditEvent::BlemishesFound { id, found }));
            }),
        );
        result.merge(self.crop_changed());
        result
    }

    /// A search ended.
    pub(super) fn on_blemishes_found(&mut self, id: u64, found: Option<Vec<Blemish>>) -> ChangeSet {
        let current = self
            .edit
            .session
            .as_ref()
            .is_some_and(|session| matches!(&session.blemishes, Blemishes::Searching(job) if job.id == id));
        if !current {
            return ChangeSet::default();
        }
        self.drop_blemishes();
        let mut result = self.crop_changed();
        if self.close_deferred.get() {
            return result;
        }
        let Some(found) = found else {
            result.merge(self.blemish_status(WorkspaceText::BlemishFailed));
            return result;
        };
        // A spot placed while the search ran covers its place, also one that still waits for its source.
        let spots: Vec<(Point, i32)> = self
            .spots()
            .into_iter()
            .map(|spot| (spot.target, spot.radius))
            .chain(self.pending_spots())
            .collect();
        let upright = self.presenter.uncropped_size();
        let places: Vec<BlemishProposal> = found
            .into_iter()
            .map(|blemish| BlemishProposal {
                center: Point {
                    x: blemish.center.x,
                    y: blemish.center.y,
                },
                radius: blemish.radius.clamp(SPOT_RADIUS_MIN, SPOT_RADIUS_MAX),
                chosen: !blemish.maybe_mole,
                maybe_mole: blemish.maybe_mole,
            })
            .filter(|place| {
                upright.is_none_or(|upright| {
                    !spots
                        .iter()
                        .any(|&(target, radius)| spot_covers(target, radius, place.center, upright))
                })
            })
            .collect();
        if places.is_empty() {
            result.merge(self.blemish_status(WorkspaceText::BlemishNone));
            return result;
        }
        if let Some(session) = self.edit.session.as_mut() {
            session.blemishes = Blemishes::Found { places, healing: None };
        }
        // The handles of the selected spot are gone while there are proposals. A held drag still needs its release.
        if !self.is_edit_dragging() {
            self.retire_selection_press();
        }
        result
    }

    /// A click at `target` of the upright photo: inside a proposal it chooses or leaves out that one. False elsewhere.
    pub(super) fn flip_blemish(&mut self, target: Point, upright: (i32, i32)) -> bool {
        let Some(Blemishes::Found { places, healing }) =
            self.edit.session.as_mut().map(|session| &mut session.blemishes)
        else {
            return false;
        };
        let Some(place) = places
            .iter_mut()
            .rev()
            .find(|place| spot_covers(place.center, place.radius, target, upright))
        else {
            return false;
        };
        if healing.is_none() {
            place.chosen = !place.chosen;
        }
        true
    }

    /// "Choose all" (`chosen`) or "Choose none". A possible mole is chosen with the others only when all are one.
    pub fn choose_blemishes(&mut self, photo: &str, folder_epoch: i64, chosen: bool) -> ChangeSet {
        if !self.takes_blemish_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let Some(Blemishes::Found { places, healing: None }) =
            self.edit.session.as_mut().map(|session| &mut session.blemishes)
        else {
            return ChangeSet::default();
        };
        let only_moles = places.iter().all(|place| place.maybe_mole);
        for place in places {
            place.chosen = chosen && (only_moles || !place.maybe_mole);
        }
        self.crop_changed()
    }

    /// "Discard": the proposals are gone.
    pub fn discard_blemishes(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_blemish_commands(photo, folder_epoch) || self.blemish_view() == BlemishView::Idle {
            return ChangeSet::default();
        }
        self.drop_blemishes();
        self.crop_changed()
    }

    /// "Cancel": a search ends; a heal gives the proposals back.
    pub fn cancel_blemishes(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_blemish_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.cancel_blemish_job();
        self.crop_changed()
    }

    /// Starts the search that waits for the full picture, once that is on screen.
    pub(super) fn sync_blemish_search(&mut self) -> ChangeSet {
        let Some(Blemishes::Waiting(visible)) = self.edit.session.as_ref().map(|session| &session.blemishes) else {
            return ChangeSet::default();
        };
        let visible = *visible;
        let (Some((_, upright)), Some(base)) = (self.mask_frame(), self.presenter.unedited_image()) else {
            return ChangeSet::default();
        };
        if is_too_small(&base, upright) {
            return ChangeSet::default();
        }
        let Some(photo) = self.edit_photo().map(str::to_owned) else {
            return ChangeSet::default();
        };
        let folder = self.workspace_revisions().folder;
        self.find_blemishes(&photo, folder, visible)
    }

    /// Stops a running search or heal; proposals stay.
    pub(super) fn cancel_blemish_job(&mut self) {
        let Some(session) = self.edit.session.as_mut() else {
            return;
        };
        match &mut session.blemishes {
            Blemishes::Waiting(_) | Blemishes::Searching(_) => session.blemishes = Blemishes::Idle,
            Blemishes::Found { healing, .. } => *healing = None,
            Blemishes::Idle => {}
        }
    }

    /// Ends the search and the proposals.
    pub(super) fn drop_blemishes(&mut self) {
        if let Some(session) = self.edit.session.as_mut() {
            session.blemishes = Blemishes::Idle;
        }
    }

    /// The sensitivity slider. With `search` the drag has ended or the slider was clicked: proposals or a running search
    /// are made again from that part, and the choices are lost.
    pub fn set_blemish_sensitivity(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        to: i32,
        search: Option<VisiblePart>,
    ) -> ChangeSet {
        if !self.takes_blemish_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        // Clamped, so the cast is exact.
        self.edit.blemish_sensitivity = to.clamp(0, 100) as u8;
        match search {
            Some(visible) if self.blemish_view() != BlemishView::Idle => {
                self.find_blemishes(photo, folder_epoch, visible)
            }
            _ => self.crop_changed(),
        }
    }

    /// "Heal N": a worker searches a source for every chosen place, then the spots are added.
    pub fn heal_blemishes(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_blemish_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let BlemishView::Proposals { chosen: 1.., .. } = self.blemish_view() else {
            return ChangeSet::default();
        };
        let spots = self.spots();
        if spots.len() + self.pending_spots().len() >= MAX_SPOTS {
            return self.blemish_status(WorkspaceText::SpotsFull);
        }
        let mut result = self.interrupt_drag();
        let (Some((look, _)), Some(base)) = (self.mask_frame(), self.presenter.unedited_image()) else {
            return result;
        };
        let places = self.blemish_proposals();
        let targets: Vec<(Point, i32)> = places
            .iter()
            .filter(|place| place.chosen)
            .map(|place| (place.center, place.radius))
            .collect();
        // No source may hold a proposal, chosen or not, or a spot.
        let avoid: Vec<(SpotPoint, i32)> = places
            .iter()
            .map(|place| disc(place.center, place.radius))
            .chain(spots.iter().map(|spot| disc(spot.target, spot.radius)))
            .collect();
        let id = self.edit.take_id();
        let cancel = CancelToken::new();
        let Some(Blemishes::Found { healing, .. }) = self.edit.session.as_mut().map(|session| &mut session.blemishes)
        else {
            return result;
        };
        *healing = Some(Healing {
            job: Job {
                id,
                cancel: cancel.clone(),
            },
            targets: targets.clone(),
        });
        let finder = Arc::clone(&self.edit.blemish_sources);
        let reader = self.presenter.develop_planes().reader();
        let inbox = self.inbox.clone();
        self.runner.run(
            HEAL_THREAD,
            Box::new(move || {
                let sources = catch_job(
                    || reader.run(|| finder(&base, &look, &targets, &avoid, &cancel)),
                    |text| {
                        AppLog::global().error(&format!("The source search of blemishes panicked: {text}"), None);
                        None
                    },
                );
                inbox.send(MainEvent::Edit(EditEvent::BlemishSources { id, sources }));
            }),
        );
        result.merge(self.crop_changed());
        result
    }

    /// The sources were searched: the places that have one become spots, as one step, the strongest first up to the
    /// limit of the photo.
    pub(super) fn on_blemish_sources(&mut self, id: u64, sources: Option<Vec<Option<Point>>>) -> ChangeSet {
        let Some(Blemishes::Found { healing, .. }) = self.edit.session.as_mut().map(|session| &mut session.blemishes)
        else {
            return ChangeSet::default();
        };
        if healing.as_ref().is_none_or(|healing| healing.job.id != id) {
            return ChangeSet::default();
        }
        let Some(healing) = healing.take() else {
            return ChangeSet::default();
        };
        let mut result = self.crop_changed();
        if self.close_deferred.get() {
            return result;
        }
        // The proposals stay: it can be tried again.
        let Some(sources) = sources else {
            result.merge(self.blemish_status(WorkspaceText::BlemishFailed));
            return result;
        };
        self.drop_blemishes();
        let count = self.spots().len();
        let room = MAX_SPOTS.saturating_sub(count + self.pending_spots().len());
        let opacity = self.edit.spot.opacity;
        let found: Vec<Spot> = healing
            .targets
            .iter()
            .zip(&sources)
            .filter_map(|(&(target, radius), &source)| {
                source.map(|source| Spot {
                    mode: SpotMode::Heal,
                    target,
                    source,
                    radius,
                    feather: HEAL_FEATHER,
                    opacity,
                })
            })
            .collect();
        let no_source = healing.targets.len().saturating_sub(found.len());
        let over = found.len().saturating_sub(room);
        let added: Vec<Spot> = found.into_iter().take(room).collect();
        if !added.is_empty() {
            let add = |locals: &mut Locals| locals.spots.extend_from_slice(&added);
            if self.is_edit_dragging() {
                result.merge(self.change_beneath_drag(|recipe| with_locals(recipe, add)));
            } else {
                result.merge(self.change_masks(Gesture::Step, Held::MaskShape, add));
                let now = self.spots().len();
                if now > count {
                    if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
                        tool.selected = now - 1;
                    }
                    self.retire_selection_press();
                }
            }
        }
        if no_source > 0 || over > 0 {
            let text = self.with_ctx(|ctx| workspace_texts::blemish_left_out(ctx.texts.code(), no_source, over));
            result.merge(self.set_edit_status(text));
        }
        result
    }

    fn blemish_status(&mut self, text: WorkspaceText) -> ChangeSet {
        let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), text));
        self.set_edit_status(text)
    }
}
