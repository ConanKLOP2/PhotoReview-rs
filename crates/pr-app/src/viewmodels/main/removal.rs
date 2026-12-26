//! Rust-only, no C# counterpart: the Remove tool of the workspace Develop. The user paints over an object, and a model
//! fills the painted area. The painting is no part of the recipe until the model has answered: then the patch is added
//! as one history step, a [`Removal`] of the local adjustments.
//!
//! The tool is the mask tool on the list of the removals: it shares the open state, the brush, the keys and the overlay.
//! The job goes the way of the other AI jobs (`ai`). The picture the model gets is the full-size one with the removals
//! before the new one applied, in list order.

use std::sync::Arc;

use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape, MAX_BLOB_SIDE};
use pr_core::edit::local::{
    LOCAL_FEATHER_MAX, LOCALS_SCALE, Locals, MAX_BRUSH_POINTS, MAX_REMOVALS, Mask, MaskTone, Point, Removal,
    RemovalMade, Shape, Stroke,
};
use pr_core::edit::recipe::{EditRecipe, RawRecipe};
use pr_core::sync::CancelToken;
use pr_imaging::ai::{StepError, holes};
use pr_imaging::develop::mask::{BrushRaster, keeps_point};
use pr_imaging::develop::render::healed_base;
use pr_imaging::pixels::PixelBuffer;

use super::ai::{AiPrepareError, Ask, Kind};
use super::edit::{Gesture, Held};
use super::masks::{MAX_BRUSH_STROKES, brush_load, with_locals};
use super::state::{ChangeSet, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::input::primitives::PointD;
use crate::localization::ai_texts::AiText;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::workspace::panels::mask_overlay::spot_point;

/// Picture pixels kept around the painted area in a patch, for the colour match after a change of the sensor values.
const PATCH_RING: usize = 16;
/// A crop larger than this is enlarged more than threefold from what the model answers.
const SOFT_SIDE: f64 = 3.0 * holes::MODEL_SIDE as f64;

/// A value of a removal that has a slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalValue {
    Opacity,
    Feather,
}

/// The strength of the noise reduction may move this far before a patch should be made again.
const NOISE_STRENGTH_SLACK: u8 = 25;

/// The denoised picture and strength a look with `recipe` shows; `None` when no noise reduction shows.
pub(super) fn shown_noise(recipe: &EditRecipe) -> Option<(BlobKey, u8)> {
    recipe
        .ai_noise
        .as_ref()
        .filter(|noise| recipe.raw.is_on() && noise.strength > 0)
        .map(|noise| (noise.base, noise.strength))
}

/// Whether the noise reduction changed so far since a patch was made that its grain no longer fits.
fn noise_moved(made: Option<(BlobKey, u8)>, now: Option<(BlobKey, u8)>) -> bool {
    match (made, now) {
        (None, None) => false,
        (Some((base, strength)), Some((other, value))) => {
            base != other || strength.abs_diff(value) > NOISE_STRENGTH_SLACK
        }
        _ => true,
    }
}

/// What a removal job is for.
#[derive(Debug, Clone)]
pub(super) struct RemovalAsk {
    /// What was painted.
    pub(super) strokes: Vec<Arc<Stroke>>,
    /// The place and the patch of the removal that is made again.
    pub(super) replace: Option<(usize, BlobKey)>,
    /// The sensor values of the picture the model gets; set when the job starts.
    pub(super) raw: RawRecipe,
    /// The noise reduction that picture shows; set when the job starts.
    pub(super) noise: Option<(BlobKey, u8)>,
    /// The patches and places of the removals that picture has applied; set when the job starts.
    pub(super) earlier: Vec<(BlobKey, (Point, Point))>,
}

/// What the model of a removal is given.
#[derive(Debug)]
pub struct FillInput {
    pub(super) picture: Arc<PixelBuffer>,
    /// One byte a pixel of `picture`.
    pub(super) painted: Vec<u8>,
    pub(super) plan: holes::Removal,
}

/// The painting that is not removed yet.
struct Painted {
    photo: String,
    folder_epoch: i64,
    strokes: Vec<Arc<Stroke>>,
    /// The strokes Ctrl+Z took back, the last one on top.
    undone: Vec<Arc<Stroke>>,
    /// The brush is held: the last stroke grows.
    open: bool,
    /// The number of the press that is painting; a press of another number begins a stroke.
    gesture: Option<u64>,
}

/// The state of the Remove tool of one window.
#[derive(Default)]
pub(super) struct RemovalState {
    painted: Option<Painted>,
    /// A removal and the deleted one before it that overlapped it, by their patches. Kept while the window lives.
    marks: Vec<(BlobKey, BlobKey)>,
}

/// Whether the sensor values moved so far since a patch was made that it should be made again: more than 1 EV of
/// exposure, highlight recovery switched on or off, or another source.
pub fn removal_raw_moved(made: RawRecipe, now: RawRecipe) -> bool {
    let (made, now) = (made.clamped(), now.clamped());
    made.source != now.source || (made.exposure - now.exposure).abs() > 100 || (made.recovery > 0) != (now.recovery > 0)
}

fn overlaps(a: (Point, Point), b: (Point, Point)) -> bool {
    a.0.x < b.1.x && b.0.x < a.1.x && a.0.y < b.1.y && b.0.y < a.1.y
}

/// Left, top, right and bottom in pixels.
type Bounds = [f64; 4];

fn union(a: Bounds, b: Bounds) -> Bounds {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn side_of(bounds: Bounds) -> f64 {
    (bounds[2] - bounds[0]).max(bounds[3] - bounds[1])
}

/// The boxes of the painting strokes, those that would share one hole joined.
fn painted_boxes(strokes: &[Arc<Stroke>], upright: (i32, i32), gap: f64) -> Vec<Bounds> {
    let scale = f64::from(LOCALS_SCALE);
    let (width, height) = (f64::from(upright.0), f64::from(upright.1));
    let mut boxes: Vec<Bounds> = Vec::new();
    for stroke in strokes.iter().filter(|stroke| !stroke.erase) {
        let radius = f64::from(stroke.radius) * width.max(height) / scale;
        let Some(mut next) = stroke
            .points
            .iter()
            .map(|point| {
                let (x, y) = (f64::from(point.x) * width / scale, f64::from(point.y) * height / scale);
                [x - radius, y - radius, x + radius, y + radius]
            })
            .reduce(union)
        else {
            continue;
        };
        let near = |a: &Bounds, b: &Bounds| {
            a[0] - b[2] <= gap && b[0] - a[2] <= gap && a[1] - b[3] <= gap && b[1] - a[3] <= gap
        };
        while let Some(at) = boxes.iter().position(|other| near(other, &next)) {
            next = union(next, boxes.swap_remove(at));
        }
        boxes.push(next);
    }
    boxes
}

/// What is said about the painting before the job starts.
fn painting_warnings(strokes: &[Arc<Stroke>], upright: (i32, i32)) -> Vec<AiText> {
    let (Ok(width), Ok(height)) = (usize::try_from(upright.0), usize::try_from(upright.1)) else {
        return Vec::new();
    };
    let grow = holes::default_grow(width, height);
    let gap = (2 * grow).max(32) as f64;
    let long = f64::from(upright.0.max(upright.1));
    let boxes = painted_boxes(strokes, upright, gap);
    let Some(all) = boxes.iter().copied().reduce(union) else {
        return Vec::new();
    };
    // The crop of `holes::plan`: the hole with a margin of three quarters of its side, at least 128 pixels.
    let soft = boxes.iter().any(|&bounds| {
        let hole = side_of(bounds) + 2.0 * grow as f64;
        (hole + 2.0 * (hole * 0.75).ceil().max(128.0)).min(long) > SOFT_SIDE
    });
    let mut warnings = Vec::new();
    // One patch holds every area: a wider one is stored reduced.
    if soft || side_of(all) > f64::from(MAX_BLOB_SIDE) {
        warnings.push(AiText::RemoveSoft);
    }
    if side_of(all) <= long / 50.0 {
        warnings.push(AiText::RemoveUseSpot);
    }
    warnings
}

/// The picture, the painted pixels and the holes for the model. Runs on a worker.
pub(super) fn prepare_fill(
    picture: Arc<PixelBuffer>,
    frame: (u32, u32),
    strokes: &[Arc<Stroke>],
    earlier: Vec<Arc<Removal>>,
    raw: RawRecipe,
    cancel: &CancelToken,
) -> Result<Box<FillInput>, AiPrepareError> {
    let unreadable = |_| AiPrepareError::Unreadable;
    let width = usize::try_from(picture.width()).map_err(|_| AiPrepareError::Unreadable)?;
    let height = usize::try_from(picture.height()).map_err(|_| AiPrepareError::Unreadable)?;
    if (u32::try_from(width), u32::try_from(height)) != (Ok(frame.0), Ok(frame.1)) {
        return Err(AiPrepareError::NotFullSize);
    }
    let look = EditLook {
        raw,
        locals: (!earlier.is_empty()).then(|| {
            Arc::new(Locals {
                removals: earlier,
                ..Locals::default()
            })
        }),
        ..EditLook::default()
    };
    let healed = healed_base(&picture, &look, cancel).map_err(|_| AiPrepareError::Unreadable)?;
    let picture = healed.unwrap_or(picture);

    let mut raster = BrushRaster::new(picture.width(), picture.height()).map_err(unreadable)?;
    raster.update(strokes);
    let length = width.checked_mul(height).ok_or(AiPrepareError::Unreadable)?;
    let mut painted = Vec::new();
    painted.try_reserve_exact(length).map_err(unreadable)?;
    let mut count = 0_u64;
    for y in 0..height {
        if cancel.is_canceled() {
            return Err(AiPrepareError::Unreadable);
        }
        painted.extend((0..width).map(|x| {
            let inside = raster.sample(x as f64, y as f64) >= 0.5;
            count += u64::from(inside);
            if inside { u8::MAX } else { 0 }
        }));
    }
    if count == 0 {
        return Err(AiPrepareError::NothingPainted);
    }
    // More than 40 %.
    if count.saturating_mul(5) > (length as u64).saturating_mul(2) {
        return Err(AiPrepareError::TooMuchPainted);
    }
    let grow = holes::default_grow(width, height);
    let plan = holes::plan(&painted, width, height, grow, cancel).map_err(|error| match error {
        StepError::CoversEverything => AiPrepareError::TooMuchPainted,
        StepError::TooManyParts => AiPrepareError::TooManyAreas,
        _ => AiPrepareError::Unreadable,
    })?;
    Ok(Box::new(FillInput { picture, painted, plan }))
}

/// The stored position of the pixel edge `pixel` of a side of `side` pixels.
fn stored_edge(pixel: usize, side: usize) -> i32 {
    let (pixel, side) = (pixel as u64, side.max(1) as u64);
    let parts = (pixel * u64::from(LOCALS_SCALE.unsigned_abs()) + side / 2) / side;
    i32::try_from(parts).unwrap_or(LOCALS_SCALE)
}

/// The patch of `filled` around the holes of `plan`, and where it lies: opaque where the model filled, and without
/// alpha the picture around it. A patch longer than a stored picture can be is reduced.
pub(super) fn make_patch(filled: &PixelBuffer, plan: &holes::Removal) -> Option<(Blob, (Point, Point))> {
    let width = usize::try_from(filled.width()).ok()?;
    let height = usize::try_from(filled.height()).ok()?;
    let stride = usize::try_from(filled.stride()).ok()?;
    let bytes = filled.bytes().ok()?;
    let limit = usize::try_from(MAX_BLOB_SIDE).ok()?;
    let [left, top, right, bottom] = plan
        .holes()
        .iter()
        .map(|hole| {
            let b = hole.bounds;
            [b.x, b.y, b.x + b.width, b.y + b.height]
        })
        .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])?;
    // The ring stays when the patch is reduced.
    let ring = PATCH_RING * (right - left).max(bottom - top).div_ceil(limit).max(1);
    let (x0, y0) = (left.saturating_sub(ring), top.saturating_sub(ring));
    let (x1, y1) = ((right + ring).min(width), (bottom + ring).min(height));
    let (across, down) = (x1.checked_sub(x0)?, y1.checked_sub(y0)?);
    let (wide, high) = (across.min(limit), down.min(limit));
    if wide == 0 || high == 0 {
        return None;
    }
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(wide * high * 4).ok()?;
    for row in 0..high {
        let rows = y0 + row * down / high..y0 + (row + 1) * down / high;
        for column in 0..wide {
            let columns = x0 + column * across / wide..x0 + (column + 1) * across / wide;
            let (mut all, mut hole) = ([0_u64; 3], [0_u64; 3]);
            let (mut total, mut covered) = (0_u64, 0_u64);
            for y in rows.clone() {
                for x in columns.clone() {
                    let at = y * stride + x * 4;
                    let inside = plan.covers(x, y);
                    for ((sum, of_hole), &value) in all.iter_mut().zip(&mut hole).zip(&bytes[at..at + 3]) {
                        *sum += u64::from(value);
                        if inside {
                            *of_hole += u64::from(value);
                        }
                    }
                    total += 1;
                    covered += u64::from(inside);
                }
            }
            // Neither range is empty: the patch is not longer than what it covers.
            let (sums, count) = if covered > 0 { (hole, covered) } else { (all, total) };
            for sum in sums {
                pixels.push(u8::try_from((sum + count / 2) / count).unwrap_or(u8::MAX));
            }
            pixels.push(u8::try_from((covered * 255 + total / 2) / total).unwrap_or(u8::MAX));
        }
    }
    let shape = BlobShape {
        width: u32::try_from(wide).ok()?,
        height: u32::try_from(high).ok()?,
        source_width: u32::try_from(width).ok()?,
        source_height: u32::try_from(height).ok()?,
    };
    let area = (
        Point {
            x: stored_edge(x0, width),
            y: stored_edge(y0, height),
        },
        Point {
            x: stored_edge(x1, width),
            y: stored_edge(y1, height),
        },
    );
    let blob = Blob {
        kind: BlobKind::Patch,
        shape,
        pixels,
    };
    Some((blob, area))
}

impl MainViewModel {
    /// The Remove tool is open.
    pub fn is_removing(&self) -> bool {
        self.mask_tool().is_some_and(|tool| tool.removing)
    }

    /// The removed objects of the photo in edit mode; empty outside it and while its recipe is read.
    pub fn removals(&self) -> Vec<Arc<Removal>> {
        self.edit_recipe()
            .and_then(|recipe| recipe.locals)
            .map(|locals| locals.removals.clone())
            .unwrap_or_default()
    }

    /// The strokes painted on the photo in edit mode that are not removed yet.
    pub fn painted_strokes(&self) -> &[Arc<Stroke>] {
        self.removal
            .painted
            .as_ref()
            .filter(|painted| {
                painted.folder_epoch == self.folder_load_epoch && Some(painted.photo.as_str()) == self.edit_photo()
            })
            .map_or(&[][..], |painted| painted.strokes.as_slice())
    }

    /// The painting as a brush mask, for the red picture.
    pub(crate) fn painted_mask(&self) -> Mask {
        Mask {
            on: true,
            invert: false,
            shape: Shape::Brush {
                strokes: self.painted_strokes().to_vec(),
            },
            range: None,
            tone: MaskTone::default(),
        }
    }

    /// What is to be said about the painting before "Remove".
    pub(crate) fn removal_warnings(&self) -> Vec<AiText> {
        self.presenter
            .uncropped_size()
            .map(|upright| painting_warnings(self.painted_strokes(), upright))
            .unwrap_or_default()
    }

    /// The removal `index` should be made again: an earlier one under it was deleted, or the sensor values moved.
    pub fn removal_is_stale(&self, index: usize) -> bool {
        let Some(recipe) = self.edit_recipe() else {
            return false;
        };
        let Some(locals) = recipe.locals.as_ref() else {
            return false;
        };
        let Some(removal) = locals.removals.get(index) else {
            return false;
        };
        let gone = |patch: BlobKey| locals.removals.iter().all(|other| other.patch != patch);
        // Without pixels: made from another picture ([`Locals::for_picture`]).
        removal.pixels.is_none()
            || removal_raw_moved(removal.raw, recipe.raw)
            || noise_moved(removal.made.noise, shown_noise(&recipe))
            || self
                .removal
                .marks
                .iter()
                .any(|&(marked, deleted)| marked == removal.patch && gone(deleted))
    }

    /// Opens the Remove tool on the `photo` and folder load the button was built for, or closes it.
    pub fn toggle_removal_tool(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        if self.is_removing() {
            return self.close_masks();
        }
        let mut result = self.close_crop();
        result.merge(self.interrupt_mask_drag());
        let last = self.removals().len().saturating_sub(1);
        result.merge(self.open_mask_tool(last, false, false));
        if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
            tool.removing = true;
            // What is painted must be seen, also after a mask that hid its red.
            tool.overlay = true;
            tool.picking = false;
            tool.adding = false;
        }
        result.merge(self.sync_range_map());
        result.merge(self.require_full_picture());
        self.retire_press();
        result.merge(self.crop_changed());
        result
    }

    /// Asks for the full-size picture: a removal fills from it, and on an unedited photo nothing else loads it. A RAW
    /// developed from its sensor data has its own.
    pub(super) fn require_full_picture(&mut self) -> ChangeSet {
        if self.edit_recipe().is_none_or(|recipe| recipe.raw.is_on()) {
            return ChangeSet::default();
        }
        let changes = self.presenter.require_original();
        if changes.is_empty() {
            ChangeSet::default()
        } else {
            self.finish_presenter_call(changes)
        }
    }

    /// The brush of the Remove tool was pressed at `from` and was at each of `to` since the last call.
    pub(super) fn paint_removal(&mut self, photo: &str, folder_epoch: i64, from: PointD, to: &[PointD]) -> ChangeSet {
        let Some((look, upright)) = self.mask_frame() else {
            return ChangeSet::default();
        };
        if !self.takes_mask_commands(photo, folder_epoch) || self.close_deferred.get() {
            return ChangeSet::default();
        }
        let mut strokes = self.painted_strokes().to_vec();
        let growing = self.is_painting() && !strokes.is_empty();
        let settings = self.edit.brush;
        let (mut stored_strokes, mut stored_points) = self
            .edit_recipe()
            .and_then(|recipe| recipe.locals)
            .map_or((0, 0), |locals| brush_load(&locals));
        stored_strokes += strokes.len();
        stored_points += strokes.iter().map(|stroke| stroke.points.len()).sum::<usize>();
        let current = if growing { strokes.pop() } else { None };
        let mut room = if current.is_none() && stored_strokes >= MAX_BRUSH_STROKES {
            0
        } else {
            MAX_BRUSH_POINTS.saturating_sub(stored_points)
        };
        let begins = current.is_none();
        let mut stroke = current.map_or_else(
            || Stroke {
                radius: settings.radius,
                hardness: 100,
                flow: 100,
                erase: settings.erase,
                points: Vec::new(),
            },
            |stroke| stroke.as_ref().clone(),
        );
        let mut full = false;
        for &at in std::iter::once(&from).filter(|_| begins).chain(to) {
            let next = spot_point(&look, upright, at);
            if stroke
                .points
                .last()
                .is_some_and(|&last| !keeps_point(last, next, stroke.radius, upright))
            {
                continue;
            }
            if room == 0 {
                full = true;
                break;
            }
            stroke.points.push(next);
            room -= 1;
        }
        let open = !stroke.points.is_empty();
        if open {
            strokes.push(Arc::new(stroke));
        }
        self.removal.painted = Some(Painted {
            photo: photo.to_owned(),
            folder_epoch,
            strokes,
            undone: Vec::new(),
            open,
            gesture: self.edit_gesture(),
        });
        let mut result = self.crop_changed();
        if full {
            let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::BrushFull));
            result.merge(self.set_edit_status(text));
        }
        result
    }

    /// The brush of the Remove tool is held, by a press that is still taken.
    fn is_painting(&self) -> bool {
        self.removal
            .painted
            .as_ref()
            .is_some_and(|painted| painted.open && painted.gesture == self.edit_gesture())
    }

    /// The brush was released: the next position begins a stroke.
    pub(super) fn end_painted_stroke(&mut self) {
        if let Some(painted) = &mut self.removal.painted {
            painted.open = false;
        }
    }

    /// Takes the whole painting away, and with it a removal of it that is still on its way.
    pub fn clear_painted(&mut self) -> ChangeSet {
        if self.removal.painted.take().is_none() {
            return ChangeSet::default();
        }
        self.cancel_new_removal(|_| true)
    }

    /// Ctrl+Z while something is painted in the Remove tool: the last stroke goes. The painting is no part of the edit
    /// history. `None`: the key is the history's.
    pub(super) fn undo_painted_stroke(&mut self) -> Option<ChangeSet> {
        if !self.is_removing() || self.is_edit_dragging() || self.painted_strokes().is_empty() {
            return None;
        }
        let painting = self.is_painting();
        let painted = self.removal.painted.as_mut()?;
        let stroke = painted.strokes.pop()?;
        painted.open = false;
        painted.undone.push(Arc::clone(&stroke));
        // A brush still held would begin the stroke again.
        if painting {
            self.retire_press();
        }
        Some(self.cancel_new_removal(|ask| ask.strokes.iter().any(|sent| Arc::ptr_eq(sent, &stroke))))
    }

    /// Ctrl+Y in the Remove tool: the stroke last taken back returns. `None`: the key is the history's.
    pub(super) fn redo_painted_stroke(&mut self) -> Option<ChangeSet> {
        if !self.is_removing() || self.is_edit_dragging() {
            return None;
        }
        let epoch = self.folder_load_epoch;
        let photo = self.edit_photo()?.to_owned();
        let painted = self
            .removal
            .painted
            .as_mut()
            .filter(|painted| painted.folder_epoch == epoch && painted.photo == photo)?;
        let stroke = painted.undone.pop()?;
        painted.strokes.push(stroke);
        Some(self.crop_changed())
    }

    /// An edit step was taken back: what Ctrl+Y brings next is that step, not an older stroke.
    pub(super) fn forget_undone_strokes(&mut self) {
        if let Some(painted) = &mut self.removal.painted {
            painted.undone.clear();
        }
    }

    /// The photo of edit mode is left.
    pub(super) fn removal_photo_left(&mut self) {
        self.removal.painted = None;
    }

    /// "Remove": the model fills what is painted.
    pub fn remove_painted(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.ai.noise_asked = false;
        if self.removals().len() >= MAX_REMOVALS {
            return self.ai_note(AiText::RemoveTooMany);
        }
        let strokes = self.painted_strokes().to_vec();
        if strokes.iter().all(|stroke| stroke.erase) {
            return self.ai_note(AiText::NothingPainted);
        }
        self.start_removal(photo, folder_epoch, strokes, None)
    }

    /// "Make again" of the removal `index`: its patch is replaced, its other values stay.
    pub fn remake_removal(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let Some(removal) = self.removals().get(index).cloned() else {
            return ChangeSet::default();
        };
        self.start_removal(
            photo,
            folder_epoch,
            removal.strokes.clone(),
            Some((index, removal.patch)),
        )
    }

    fn start_removal(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        strokes: Vec<Arc<Stroke>>,
        replace: Option<(usize, BlobKey)>,
    ) -> ChangeSet {
        // Also here: the photo can have been presented again since the tool opened.
        let mut result = self.require_full_picture();
        result.merge(self.start_ai(Ask {
            photo: photo.to_owned(),
            folder_epoch,
            kind: Kind::Removal(RemovalAsk {
                strokes,
                replace,
                raw: RawRecipe::default(),
                noise: None,
                earlier: Vec::new(),
            }),
        }));
        result
    }

    /// The removals that are applied before the one a job is for.
    pub(super) fn earlier_removals(&self, replace: Option<(usize, BlobKey)>) -> Vec<Arc<Removal>> {
        let mut removals = self.removals();
        if let Some((at, key)) = replace
            && let Some(index) = held_at(&removals, at, key)
        {
            removals.truncate(index);
        }
        removals
    }

    /// The patch a job made, as a new removal or in the one that is made again, as one step.
    pub(super) fn add_removal(
        &mut self,
        ask: RemovalAsk,
        key: BlobKey,
        pixels: Arc<Blob>,
        area: (Point, Point),
    ) -> ChangeSet {
        // No tool is closed for an answer: the crop frame may be open by now.
        let mut result = ChangeSet::default();
        let removals = self.removals();
        let index = match ask.replace {
            // The removal was deleted or made again meanwhile.
            Some((at, old)) => match held_at(&removals, at, old) {
                Some(index) => index,
                None => return result,
            },
            None => {
                let points: usize = self
                    .edit_recipe()
                    .and_then(|recipe| recipe.locals)
                    .map_or(0, |locals| brush_load(&locals).1)
                    + ask.strokes.iter().map(|stroke| stroke.points.len()).sum::<usize>();
                if removals.len() >= MAX_REMOVALS {
                    result.merge(self.ai_note(AiText::RemoveTooMany));
                    return result;
                }
                if points > MAX_BRUSH_POINTS {
                    let text =
                        self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::BrushFull));
                    result.merge(self.set_edit_status(text));
                    return result;
                }
                removals.len()
            }
        };
        let replaced = ask.replace.map(|(_, old)| old);
        let added = Removal {
            on: true,
            strokes: ask.strokes.clone(),
            patch: key,
            pixels: Some(pixels),
            area,
            opacity: 100,
            feather: 0,
            raw: ask.raw,
            made: RemovalMade {
                of: self.edit_picture(),
                noise: ask.noise,
            },
        };
        let change = move |locals: &mut Locals| {
            if replaced.is_none() {
                locals.removals.push(Arc::new(added.clone()));
            } else if let Some(held) = locals.removals.get_mut(index) {
                let held = Arc::make_mut(held);
                held.patch = added.patch;
                held.pixels.clone_from(&added.pixels);
                held.area = added.area;
                held.raw = added.raw;
                held.made = added.made;
            }
        };
        if self.is_edit_dragging() {
            result.merge(self.change_beneath_drag(|recipe| with_locals(recipe, &change)));
        } else {
            result.merge(self.change_masks(Gesture::Step, Held::MaskShape, &change));
        }
        if !self.removals().get(index).is_some_and(|removal| removal.patch == key) {
            return result;
        }
        if let Some(old) = replaced {
            // Another patch leaves the marks of the old one for an undo; the same patch made again loses them.
            if old == key {
                self.removal.marks.retain(|&(marked, _)| marked != key);
            }
        } else if let Some(painted) = &mut self.removal.painted {
            // What was painted while the model worked stays.
            painted
                .strokes
                .retain(|stroke| !ask.strokes.iter().any(|sent| Arc::ptr_eq(sent, stroke)));
        }
        // A removal under this one can have left the list while the model worked.
        let now = self.removals();
        for &(under, covered) in &ask.earlier {
            let mark = (key, under);
            if now.iter().all(|removal| removal.patch != under)
                && overlaps(area, covered)
                && !self.removal.marks.contains(&mark)
            {
                self.removal.marks.push(mark);
            }
        }
        // A held slider or brush goes on: its press stays valid and the selection stays.
        if self.is_edit_dragging() || self.is_painting() {
            result.merge(self.crop_changed());
            return result;
        }
        if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
            && tool.removing
        {
            tool.selected = index;
        }
        // A handle or a line of another tool may be held.
        if !self.is_in_photo_tool() {
            self.retire_press();
        }
        result.merge(self.crop_changed());
        result
    }

    /// Opens the tool on the removal `index`, or selects it.
    pub fn select_removal(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) || index >= self.removals().len() {
            return ChangeSet::default();
        }
        let mut result = if self.is_removing() {
            self.interrupt_mask_drag()
        } else {
            self.toggle_removal_tool(photo, folder_epoch)
        };
        if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
            tool.selected = index;
        }
        self.retire_press();
        result.merge(self.crop_changed());
        result
    }

    /// Turns the removal `index` on or off.
    pub fn toggle_removal(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_removal(Gesture::Step, Held::MaskShape, index, |removal| {
            removal.on = !removal.on
        })
    }

    /// Sets a value of the removal `index`; `drag`: the slider is held, ended by [`Self::edit_drag_end`].
    pub fn set_removal_value(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        index: usize,
        value: RemovalValue,
        to: i32,
        drag: bool,
    ) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) || !self.is_removing() {
            return ChangeSet::default();
        }
        let gesture = if drag { self.drag_gesture() } else { Gesture::Step };
        self.change_removal(gesture, Held::RemovalSlider, index, |removal| match value {
            RemovalValue::Opacity => removal.opacity = to.clamp(1, 100),
            RemovalValue::Feather => removal.feather = to.clamp(0, LOCAL_FEATHER_MAX),
        })
    }

    /// Removes the removal `index`, as one step. Later ones stay; those that overlap it are marked.
    pub fn delete_removal(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        let removals = self.removals();
        let count = removals.len();
        let Some(deleted) = removals.get(index) else {
            return ChangeSet::default();
        };
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let selected = self.mask_tool().filter(|tool| tool.removing).map(|tool| tool.selected);
        let result = self.change_masks(Gesture::Step, Held::MaskShape, |locals| {
            if index < locals.removals.len() {
                locals.removals.remove(index);
            }
        });
        if self.removals().len() < count {
            for later in &removals[index + 1..] {
                let mark = (later.patch, deleted.patch);
                if overlaps(later.area, deleted.area) && !self.removal.marks.contains(&mark) {
                    self.removal.marks.push(mark);
                }
            }
            if let Some(at) = selected
                && let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
            {
                tool.selected = if at > index { at - 1 } else { at };
            }
            self.retire_press();
        }
        result
    }

    fn change_removal(
        &mut self,
        gesture: Gesture,
        held: Held,
        index: usize,
        change: impl FnOnce(&mut Removal),
    ) -> ChangeSet {
        self.change_masks(gesture, held, |locals| {
            if let Some(removal) = locals.removals.get_mut(index) {
                change(Arc::make_mut(removal));
            }
        })
    }
}

/// The removal that holds the patch `key`: the one at `at` while it still does.
fn held_at(removals: &[Arc<Removal>], at: usize, key: BlobKey) -> Option<usize> {
    if removals.get(at).is_some_and(|removal| removal.patch == key) {
        Some(at)
    } else {
        removals.iter().position(|removal| removal.patch == key)
    }
}

#[cfg(test)]
mod noise_tests {
    use pr_core::edit::blob_store::BlobKey;

    use super::noise_moved;

    #[test]
    fn a_patch_follows_the_noise_reduction_only_within_the_slack() {
        let key = |digit: &str| BlobKey::parse(&digit.repeat(64)).expect("key");
        let made = Some((key("a"), 60));

        assert!(!noise_moved(None, None));
        assert!(!noise_moved(made, Some((key("a"), 85))));
        assert!(noise_moved(made, Some((key("a"), 86))));
        assert!(noise_moved(made, Some((key("b"), 60))));
        assert!(noise_moved(made, None));
        assert!(noise_moved(None, made));
    }
}
