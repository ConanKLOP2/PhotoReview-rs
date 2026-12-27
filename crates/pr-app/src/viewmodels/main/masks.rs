//! Rust-only, no C# counterpart: the mask tool of the workspace Develop (the gradient and radial masks of a photo). The
//! masks are part of the recipe, so every change goes the way of the other edit values: one history step per click or
//! drag, saved like them, taken back by Ctrl+Z.
//!
//! The spot tool is the same tool on the other list of the local adjustments: it shares the open state, the keys and the
//! overlay. A click has no source yet, and the view model has no pixels to choose one: a worker searches it on the
//! unedited picture on screen, and only then the spot is added, under a drag the user holds at that moment. A search
//! whose photo or list is gone, or whose photo is reset, is dropped.
//!
//! A brush mask is painted: a press is one stroke and one history step. While it is held, the stroke is the last one of
//! the mask, and every new position is added to it from the recipe the press began with. A full photo takes no more
//! points; nothing is trimmed.

use std::sync::{Arc, Mutex, PoisonError};

use pr_core::edit::local::{
    BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, LOCAL_FEATHER_MAX, Locals, MAX_BRUSH_POINTS, MAX_MASKS, MAX_RANGE_COLORS,
    MAX_SPOTS, Mask, MaskTone, Point, RANGE_VALUE_MAX, Range, RangeKind, SPOT_RADIUS_MAX, SPOT_RADIUS_MIN, Shape, Spot,
    SpotMode, Stroke,
};
use pr_core::edit::recipe::{EditRecipe, SLIDER_LIMIT};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::mask::keeps_point;
use pr_imaging::develop::render::healed_base;
use pr_imaging::develop::spot::{FEATHER_DEFAULT, OPACITY_MAX, RADIUS_DEFAULT, SpotPoint, find_source};

use super::edit::{EditEvent, Gesture, Held};
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::primitives::PointD;
use crate::input::review_command::ReviewCommand;
use crate::localization::range_texts::{self, RangeText};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::misc::app_log::AppLog;
use crate::viewmodels::edit::EditParam;
use crate::workspace::layout::WorkspaceView;
use crate::workspace::panels::mask_overlay::{
    Picture, dragged_shape, moved_spot_point, picked_color, spot_at, spot_covers, spot_point,
};

/// Thread name of the search for the source of a spot.
const SPOT_THREAD: &str = "PhotoReviewRs.SpotSearch";

/// Chooses where a new spot copies from: the unedited picture, the look of the recipe (its spots are applied first), the
/// target and the radius. `None` when the photo has no room for a source or cannot be searched. Runs on a worker.
pub type SpotFinder = Arc<dyn Fn(&PlatformImage, &EditLook, Point, i32, &CancelToken) -> Option<Point> + Send + Sync>;

/// The production [`SpotFinder`]. An image without pixels has no source.
pub fn find_spot_source(
    base: &PlatformImage,
    look: &EditLook,
    target: Point,
    radius: i32,
    cancel: &CancelToken,
) -> Option<Point> {
    let pixels = base.as_pixels()?;
    // The spots already there are not to be copied from.
    let healed = match healed_base(pixels, look, cancel) {
        Ok(healed) => healed,
        Err(error) => {
            if !cancel.is_canceled() {
                AppLog::global().error("The spots could not be applied for a source search", Some(&error));
            }
            return None;
        }
    };
    let image = healed.as_deref().unwrap_or(pixels);
    let target = SpotPoint {
        x: target.x,
        y: target.y,
    };
    match find_source(image, target, radius) {
        Ok(source) => source.map(|source| Point {
            x: source.x,
            y: source.y,
        }),
        Err(error) => {
            AppLog::global().error("A source for a spot could not be searched", Some(&error));
            None
        }
    }
}

/// Runs `finder` for one search at a time, holding `turn`: a search may make a full-size copy of the picture with the
/// spots applied (when the renders keep none it can use), and clicks faster than the searches must not add those copies
/// up. A search dropped while it waited does not run.
pub fn one_search_at_a_time(turn: Arc<Mutex<()>>, finder: SpotFinder) -> SpotFinder {
    Arc::new(
        move |base: &PlatformImage, look: &EditLook, target: Point, radius: i32, cancel: &CancelToken| {
            let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
            if cancel.is_canceled() {
                return None;
            }
            finder(base, look, target, radius, cancel)
        },
    )
}

/// What the next spot is like. Kept while the window lives; not part of any recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpotSettings {
    /// As [`Spot::radius`].
    pub radius: i32,
    /// As [`Spot::feather`].
    pub feather: i32,
    /// As [`Spot::opacity`].
    pub opacity: i32,
}

impl Default for SpotSettings {
    fn default() -> Self {
        Self {
            radius: RADIUS_DEFAULT,
            feather: FEATHER_DEFAULT,
            opacity: OPACITY_MAX,
        }
    }
}

/// The radius one size of `[`, `]` or the wheel away: about an eighth, larger when `way` is above zero.
fn stepped_radius(radius: i32, way: i32) -> i32 {
    let step = (radius / 8).max(50);
    radius
        .saturating_add(step.saturating_mul(way.signum()))
        .clamp(SPOT_RADIUS_MIN, SPOT_RADIUS_MAX)
}

/// A clicked place that waits for its source. Dropping it stops the search.
pub(super) struct SpotSearch {
    id: u64,
    target: Point,
    /// What the spot was to be like at the click.
    settings: SpotSettings,
    cancel: CancelToken,
}

impl Drop for SpotSearch {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// A value of a spot that has a slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotValue {
    /// The radius.
    Size,
    Feather,
    Opacity,
}

/// The values of a mask, in the order of its sliders. Each has the name and the unit of the parameter of the whole
/// photo, and the range of [`mask_param_range`].
pub const MASK_PARAMS: [EditParam; 13] = [
    EditParam::Exposure,
    EditParam::Temperature,
    EditParam::Tint,
    EditParam::Contrast,
    EditParam::Highlights,
    EditParam::Shadows,
    EditParam::Whites,
    EditParam::Blacks,
    EditParam::Saturation,
    EditParam::Sharpen,
    EditParam::NoiseLuminance,
    EditParam::Clarity,
    EditParam::Texture,
];

/// The range of a mask slider. Sharpening and noise reduction of a mask are added to those of the whole photo, so they
/// also go below 0; the others have the range of the whole photo.
pub fn mask_param_range(param: EditParam) -> (i32, i32) {
    match param {
        EditParam::Sharpen | EditParam::NoiseLuminance => (-SLIDER_LIMIT, SLIDER_LIMIT),
        _ => param.range(),
    }
}

/// What a new mask is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskKind {
    Linear,
    Radial,
    /// Painted on the photo.
    Brush,
    /// The whole photo, limited by brightness.
    Luminance,
    /// The whole photo, limited by likeness to colours picked on it.
    Color,
    /// A brush that softens skin.
    SoftSkin,
    /// A brush that whitens teeth.
    Teeth,
    /// A brush that brightens eyes.
    Eyes,
    /// A brush for red eyes.
    RedEye,
}

impl MaskKind {
    /// The brush masks of the Retouch panel, in the order of their buttons.
    pub const PORTRAIT: [Self; 4] = [Self::SoftSkin, Self::Teeth, Self::Eyes, Self::RedEye];

    /// The values a new mask starts with.
    fn tone(self) -> MaskTone {
        let none = MaskTone::default();
        match self {
            Self::SoftSkin => MaskTone {
                texture: -70,
                clarity: -15,
                ..none
            },
            Self::Teeth => MaskTone {
                saturation: -40,
                exposure: 20,
                ..none
            },
            Self::Eyes => MaskTone {
                exposure: 30,
                clarity: 20,
                sharpness: 20,
                ..none
            },
            Self::RedEye => MaskTone {
                saturation: -100,
                exposure: -100,
                ..none
            },
            Self::Linear | Self::Radial | Self::Brush | Self::Luminance | Self::Color => none,
        }
    }

    /// The size of the brush when a mask of the Retouch panel is added, as [`BrushSettings::radius`].
    fn brush_radius(self) -> Option<i32> {
        match self {
            Self::SoftSkin => Some(3_000),
            Self::Teeth | Self::Eyes | Self::RedEye => Some(600),
            Self::Linear | Self::Radial | Self::Brush | Self::Luminance | Self::Color => None,
        }
    }
}

/// What a mask is limited by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeChoice {
    None,
    Luminance,
    Color,
}

/// Most brush strokes of one photo, over all masks and removals: with [`MAX_BRUSH_POINTS`] they always fit the stored form.
pub const MAX_BRUSH_STROKES: usize = 1000;

/// What the next brush stroke is like. Kept while the window lives; not part of any recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrushSettings {
    /// As [`Stroke::radius`].
    pub radius: i32,
    /// `0..=100`: 100 less the [`Stroke::hardness`].
    pub softness: i32,
    /// `1..=100`.
    pub flow: i32,
    pub erase: bool,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self {
            radius: 5_000,
            softness: 50,
            flow: 100,
            erase: false,
        }
    }
}

/// A value of the brush that has a slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrushValue {
    Size,
    Softness,
    Flow,
}

/// The strokes and the points of all brush masks and removals of `locals`.
pub(super) fn brush_load(locals: &Locals) -> (usize, usize) {
    locals.strokes().fold((0, 0), |(strokes, points), stroke| {
        (strokes + 1, points + stroke.points.len())
    })
}

/// Adds to `stroke` the pointer positions `from`, the press that begins it, and `to` that are far enough from the
/// point before. `room` is how many points may still be added; true when one more was due.
pub(super) fn append_points(
    stroke: &mut Stroke,
    look: &EditLook,
    upright: (i32, i32),
    from: Option<PointD>,
    to: &[PointD],
    mut room: usize,
) -> bool {
    for &at in from.iter().chain(to) {
        let next = spot_point(look, upright, at);
        if stroke
            .points
            .last()
            .is_some_and(|&last| !keeps_point(last, next, stroke.radius, upright))
        {
            continue;
        }
        if room == 0 {
            return true;
        }
        stroke.points.push(next);
        room -= 1;
    }
    false
}

/// [`MaskTool::selected`] in the spot tool while no spot is selected.
const NO_SPOT: usize = usize::MAX;

/// The open mask tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskTool {
    /// The index of the mask (of the spot, in the spot tool) the keys, the sliders and the handles act on.
    pub selected: usize,
    /// The selected mask is shown in red over the photo; in the spot tool the rings of the spots are shown.
    pub overlay: bool,
    /// The selected mask was just added: a drag on the photo places it.
    pub fresh: bool,
    /// This is the spot tool.
    pub spots: bool,
    /// This is the Remove tool; `selected` is a removal.
    pub removing: bool,
    /// A click on the photo picks a colour for the range of the selected mask.
    pub picking: bool,
    /// A picked colour is added to the ones of the range instead of replacing them.
    pub adding: bool,
}

/// A value of a mask that has a slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskValue {
    /// The index in [`MASK_PARAMS`].
    Tone(usize),
    /// Of a radial mask only.
    Feather,
    /// Of a luminance range only.
    Range(RangeValue),
    /// Of a colour range only.
    Tolerance,
}

/// The values of a luminance range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeValue {
    From,
    To,
    SoftFrom,
    SoftTo,
}

impl RangeValue {
    /// In the order of the sliders.
    pub const ALL: [Self; 4] = [Self::From, Self::To, Self::SoftFrom, Self::SoftTo];
}

/// A drag of the selected mask on the photo. Positions are fractions 0..=1 of the photo as it is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MaskDrag {
    /// A handle is this far from where it was pressed.
    Handle(crate::workspace::panels::mask_overlay::MaskHandle, PointD),
    /// A new mask is drawn: a gradient from `from` to `to`, a radial one from its centre `from` out to `to`.
    Place { from: PointD, to: PointD },
}

/// The feather a new radial mask has, and the one a double click gives back.
pub const DEFAULT_FEATHER: i32 = 50;

/// The value number `at` of [`MASK_PARAMS`] of `tone`; 0 beyond them.
pub fn mask_tone_value(tone: MaskTone, at: usize) -> i32 {
    let mut tone = tone;
    tone_field(&mut tone, at).map_or(0, |value| *value)
}

fn tone_field(tone: &mut MaskTone, at: usize) -> Option<&mut i32> {
    Some(match at {
        0 => &mut tone.exposure,
        1 => &mut tone.temperature,
        2 => &mut tone.tint,
        3 => &mut tone.contrast,
        4 => &mut tone.highlights,
        5 => &mut tone.shadows,
        6 => &mut tone.whites,
        7 => &mut tone.blacks,
        8 => &mut tone.saturation,
        9 => &mut tone.sharpness,
        10 => &mut tone.noise,
        11 => &mut tone.clarity,
        12 => &mut tone.texture,
        _ => return None,
    })
}

pub(super) fn with_locals(recipe: EditRecipe, change: impl FnOnce(&mut Locals)) -> EditRecipe {
    let mut locals = recipe.locals.as_deref().cloned().unwrap_or_default();
    change(&mut locals);
    EditRecipe {
        locals: (!locals.is_empty()).then(|| Arc::new(locals)),
        ..recipe
    }
}

fn new_luma_range() -> Range {
    Range {
        invert: false,
        kind: RangeKind::default_luma(),
    }
}

fn new_color_range() -> Range {
    Range {
        invert: false,
        kind: RangeKind::default_color(),
    }
}

/// The colours of the range of `mask`; `None` without a colour range.
fn colors_of(mask: &Mask) -> Option<&[[u8; 3]]> {
    match &mask.range {
        Some(Range {
            kind: RangeKind::Color { colors, .. },
            ..
        }) => Some(colors),
        _ => None,
    }
}

/// `From` above `To` takes `To` along, and the other way round.
fn set_range_value(range: &mut Range, which: RangeValue, to: i32) {
    let RangeKind::Luma {
        from,
        to: upper,
        soft_from,
        soft_to,
    } = &mut range.kind
    else {
        return;
    };
    let value = to.clamp(0, RANGE_VALUE_MAX);
    match which {
        RangeValue::From => {
            *from = value;
            *upper = (*upper).max(value);
        }
        RangeValue::To => {
            *upper = value;
            *from = (*from).min(value);
        }
        RangeValue::SoftFrom => *soft_from = value,
        RangeValue::SoftTo => *soft_to = value,
    }
}

/// Where a new mask lies until it is dragged: a gradient down from the upper part, an ellipse in the middle.
fn new_mask(kind: MaskKind) -> Mask {
    let shape = match kind {
        MaskKind::Linear => Shape::Linear {
            from: Point { x: 50_000, y: 20_000 },
            to: Point { x: 50_000, y: 60_000 },
        },
        MaskKind::Radial => Shape::Radial {
            center: Point { x: 50_000, y: 50_000 },
            rx: 25_000,
            ry: 18_000,
            angle: 0,
            feather: DEFAULT_FEATHER,
        },
        MaskKind::Brush | MaskKind::SoftSkin | MaskKind::Teeth | MaskKind::Eyes | MaskKind::RedEye => {
            Shape::Brush { strokes: Vec::new() }
        }
        MaskKind::Luminance | MaskKind::Color => Shape::All,
    };
    let range = match kind {
        MaskKind::Luminance => Some(new_luma_range()),
        MaskKind::Color => Some(new_color_range()),
        MaskKind::Linear
        | MaskKind::Radial
        | MaskKind::Brush
        | MaskKind::SoftSkin
        | MaskKind::Teeth
        | MaskKind::Eyes
        | MaskKind::RedEye => None,
    };
    Mask {
        on: true,
        invert: false,
        shape,
        range,
        tone: kind.tone(),
    }
}

impl MainViewModel {
    /// The mask tool is open.
    pub fn is_masking(&self) -> bool {
        self.edit
            .session
            .as_ref()
            .is_some_and(|session| session.masking.is_some())
    }

    /// The open mask tool, its selection inside the list of [`Self::masks`].
    pub fn mask_tool(&self) -> Option<MaskTool> {
        let tool = self.edit.session.as_ref()?.masking?;
        let count = if tool.spots {
            self.spots().len()
        } else if tool.removing {
            self.removals().len()
        } else {
            self.masks().len()
        };
        // A step back can leave the tool on a mask without a colour range, or beyond the list.
        let picking = tool.picking
            && !tool.spots
            && !tool.removing
            && tool.selected < count
            && self
                .masks()
                .get(tool.selected)
                .is_some_and(|mask| colors_of(mask).is_some());
        Some(MaskTool {
            picking,
            // A step back can take the selected spot away: another one must not take its place under the wheel.
            selected: if tool.spots && tool.selected >= count {
                NO_SPOT
            } else {
                tool.selected.min(count.saturating_sub(1))
            },
            // A reset can drop the added mask: nothing is left to place.
            fresh: tool.fresh && !tool.removing && tool.selected < count,
            ..tool
        })
    }

    /// The masks of the photo in edit mode; empty outside it and while its recipe is read.
    pub fn masks(&self) -> Vec<Arc<Mask>> {
        self.edit_recipe()
            .and_then(|recipe| recipe.locals)
            .map(|locals| locals.masks.clone())
            .unwrap_or_default()
    }

    /// The index and the mask the open tool acts on.
    pub fn selected_mask(&self) -> Option<(usize, Arc<Mask>)> {
        let at = self.mask_tool().filter(|tool| !tool.spots && !tool.removing)?.selected;
        self.masks().get(at).map(|mask| (at, Arc::clone(mask)))
    }

    /// The look of the recipe and the size of the upright photo, while the mask tool is open and the screen shows a
    /// picture of that size: only then does a position on screen say where it lies on the photo.
    pub fn mask_frame(&self) -> Option<(EditLook, (i32, i32))> {
        if !self.is_masking() || self.is_before_shown() {
            return None;
        }
        let look = self.placed_look(EditLook::of(&self.edit_recipe()?));
        let (width, height) = self.presenter.uncropped_size()?;
        let shown = (
            self.presenter.current_original_width(),
            self.presenter.current_original_height(),
        );
        (shown == look.size(width, height)).then_some((look, (width, height)))
    }

    /// The red picture of `mask` over the photo of [`Self::mask_frame`]; made anew only when its place changed.
    pub(crate) fn mask_picture(&self, look: &EditLook, upright: (i32, i32), mask: &Mask) -> Option<Picture> {
        let map = mask.range.as_ref().and_then(|_| self.range_map());
        self.edit.mask_picture.get(look, upright, mask, map.as_deref())
    }

    /// The selected mask is a brush that still has the values of a button of the Retouch panel: nothing else says
    /// which button made a mask.
    pub fn portrait_mask_selected(&self) -> bool {
        self.selected_mask().is_some_and(|(_, mask)| {
            matches!(mask.shape, Shape::Brush { .. }) && MaskKind::PORTRAIT.iter().any(|kind| kind.tone() == mask.tone)
        })
    }

    /// The selected mask is shown in red: while the overlay is on, and a portrait brush also during its stroke, so that
    /// its effect is seen as soon as the button is let go.
    pub fn mask_shown_in_red(&self) -> bool {
        self.mask_tool().is_some_and(|tool| tool.overlay)
            || (self.held_by_drag() == Some(Held::MaskShape) && self.portrait_mask_selected())
    }

    /// Adds a mask of `kind` on the `photo` and folder load the button was built for, and opens the tool on it. Refused
    /// outside the workspace, for another photo and for a ninth mask.
    pub fn add_mask(&mut self, photo: &str, folder_epoch: i64, kind: MaskKind) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let portrait = MaskKind::PORTRAIT.contains(&kind);
        let after_portrait = self.portrait_mask_selected();
        let count = self.masks().len();
        if count >= MAX_MASKS {
            let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::MasksFull));
            return self.set_edit_status(text);
        }
        let mut result = self.close_crop();
        result.merge(self.change_masks(Gesture::Step, Held::MaskShape, |locals| {
            locals.masks.push(Arc::new(new_mask(kind)));
        }));
        if self.masks().len() > count {
            // Erase left on from another brush would make the new one paint nothing.
            if kind == MaskKind::Brush || portrait {
                self.edit.brush.erase = false;
            }
            if let Some(radius) = kind.brush_radius() {
                self.edit.brush.radius = radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
            }
            // A brush is painted, not placed, and the whole photo has no place.
            let placed = matches!(kind, MaskKind::Linear | MaskKind::Radial);
            result.merge(self.open_mask_tool(count, placed, false));
            if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
                tool.picking |= kind == MaskKind::Color;
                // The effect of a portrait brush is to be seen, not its red; the next other mask is red again.
                tool.overlay = !portrait && (tool.overlay || after_portrait);
            }
            // A press on a row of the shorter list must not be released as one of this list.
            self.retire_press();
        }
        result
    }

    /// Opens the tool on the mask `index`, or selects it.
    pub fn select_mask(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) || index >= self.masks().len() {
            return ChangeSet::default();
        }
        let fresh = self
            .mask_tool()
            .is_some_and(|tool| tool.selected == index && tool.fresh);
        let mut result = self.close_crop();
        result.merge(self.interrupt_drag());
        result.merge(self.open_mask_tool(index, fresh, false));
        result
    }

    /// Turns the mask `index` on or off.
    pub fn toggle_mask(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        self.change_mask(photo, folder_epoch, index, |mask| mask.on = !mask.on)
    }

    /// Swaps the inside and the outside of the mask `index`.
    pub fn invert_mask(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        self.change_mask(photo, folder_epoch, index, |mask| mask.invert = !mask.invert)
    }

    /// Limits the mask `index` by brightness or by colour, or takes its range away, as one step. Another kind starts
    /// with its defaults. A mask of the whole photo keeps its range: without it, it would not be limited at all.
    pub fn limit_mask(&mut self, photo: &str, folder_epoch: i64, index: usize, limit: RangeChoice) -> ChangeSet {
        let before = self.masks().get(index).cloned();
        // The stored flag, not `mask_tool()`: a step back hides the picking of a mask without a colour range and
        // keeps it stored, to come back with the next colour range.
        let was_picking = self
            .edit
            .session
            .as_ref()
            .and_then(|session| session.masking)
            .is_some_and(|tool| tool.picking && tool.selected == index);
        let mut result = self.change_mask(photo, folder_epoch, index, |mask| {
            if matches!(mask.shape, Shape::All) {
                return;
            }
            let chosen = match &mask.range {
                None => RangeChoice::None,
                Some(Range {
                    kind: RangeKind::Luma { .. },
                    ..
                }) => RangeChoice::Luminance,
                Some(Range {
                    kind: RangeKind::Color { .. },
                    ..
                }) => RangeChoice::Color,
            };
            if chosen != limit {
                mask.range = match limit {
                    RangeChoice::None => None,
                    RangeChoice::Luminance => Some(new_luma_range()),
                    RangeChoice::Color => Some(new_color_range()),
                };
            }
        });
        if was_picking && self.masks().get(index).cloned() != before {
            result.merge(self.set_picking(false));
        }
        result
    }

    /// Starts or stops picking colours on the photo for the selected mask, on the `photo` and folder load the button
    /// was built for.
    pub fn toggle_color_pick(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        let Some(tool) = self.color_tool(photo, folder_epoch) else {
            return ChangeSet::default();
        };
        let mut result = self.interrupt_mask_drag();
        result.merge(self.set_picking(!tool.picking));
        result
    }

    /// Whether the next picked colour is added to the range or replaces its colours.
    pub fn toggle_color_add(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if self.color_tool(photo, folder_epoch).is_none() {
            return ChangeSet::default();
        }
        if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
            tool.adding = !tool.adding;
        }
        self.crop_changed()
    }

    /// A click at the fraction `at` of the picture on screen while picking: the colour there replaces the colours of
    /// the range of the mask `index`, or joins them, as one step. Refused like a mask drag, for a mask that is not the
    /// selected one and until the colours of the photo are read.
    pub fn pick_range_color(&mut self, photo: &str, folder_epoch: i64, index: usize, at: PointD) -> ChangeSet {
        let Some(tool) = self.color_tool(photo, folder_epoch).filter(|tool| tool.picking) else {
            return ChangeSet::default();
        };
        if self.close_deferred.get() {
            return ChangeSet::default();
        }
        let Some((look, upright)) = self.mask_frame() else {
            return ChangeSet::default();
        };
        let Some((_, mask)) = self.selected_mask().filter(|&(selected, _)| selected == index) else {
            return ChangeSet::default();
        };
        let Some(map) = self.range_map() else {
            return ChangeSet::default();
        };
        if tool.adding && colors_of(&mask).is_some_and(|colors| colors.len() >= MAX_RANGE_COLORS) {
            let text = self.with_ctx(|ctx| range_texts::text_for(ctx.texts.code(), RangeText::ColorsFull));
            return self.set_edit_status(text);
        }
        let color = picked_color(&look, upright, &map.map, at);
        let mut result = self.change_mask(photo, folder_epoch, index, |mask| {
            if let Some(Range {
                kind: RangeKind::Color { colors, .. },
                ..
            }) = &mut mask.range
            {
                if !tool.adding {
                    colors.clear();
                }
                colors.push(color);
            }
        });
        let taken = self
            .masks()
            .get(index)
            .is_some_and(|mask| colors_of(mask).is_some_and(|colors| colors.contains(&color)));
        if taken && !tool.adding {
            result.merge(self.set_picking(false));
        }
        result
    }

    /// Takes the colour number `at` out of the range of the mask `index`, as one step.
    pub fn remove_range_color(&mut self, photo: &str, folder_epoch: i64, index: usize, at: usize) -> ChangeSet {
        let count = |vm: &Self| {
            vm.masks()
                .get(index)
                .and_then(|mask| colors_of(mask).map(<[_]>::len))
                .unwrap_or(0)
        };
        let before = count(self);
        if at >= before {
            return ChangeSet::default();
        }
        let result = self.change_mask(photo, folder_epoch, index, |mask| {
            if let Some(Range {
                kind: RangeKind::Color { colors, .. },
                ..
            }) = &mut mask.range
                && at < colors.len()
            {
                colors.remove(at);
            }
        });
        if count(self) < before {
            // A press on a swatch of the longer list must not be released as one of this list.
            self.retire_press();
        }
        result
    }

    /// Esc: picking stops first, then the tool closes.
    pub(super) fn escape_masks(&mut self) -> ChangeSet {
        if self.mask_tool().is_some_and(|tool| tool.picking) {
            // Enter gets here with a slider still held: the drag ends before its press is retired.
            let mut result = self.interrupt_mask_drag();
            result.merge(self.set_picking(false));
            return result;
        }
        self.close_masks()
    }

    /// The open tool, when its commands are taken and the selected mask has a colour range.
    fn color_tool(&self, photo: &str, folder_epoch: i64) -> Option<MaskTool> {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return None;
        }
        let (_, mask) = self.selected_mask()?;
        colors_of(&mask)?;
        self.mask_tool()
    }

    fn set_picking(&mut self, on: bool) -> ChangeSet {
        // After a step back the stored index can lie beyond the list: it is the mask acted on that is picked for.
        let selected = self.mask_tool().map(|tool| tool.selected);
        if let Some(selected) = selected
            && let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
        {
            tool.selected = selected;
            tool.picking = on;
        }
        // What a press on the photo does changes with it.
        self.retire_press();
        self.crop_changed()
    }

    /// Swaps what the range of the mask `index` selects.
    pub fn invert_mask_range(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        self.change_mask(photo, folder_epoch, index, |mask| {
            if let Some(range) = &mut mask.range {
                range.invert = !range.invert;
            }
        })
    }

    /// Removes the mask `index`, as one step.
    pub fn delete_mask(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        let count = self.masks().len();
        if !self.takes_mask_commands(photo, folder_epoch) || index >= count {
            return ChangeSet::default();
        }
        let selected = self
            .mask_tool()
            .filter(|tool| !tool.spots && !tool.removing)
            .map(|tool| tool.selected);
        let mut result = self.change_masks(Gesture::Step, Held::MaskShape, |locals| {
            if index < locals.masks.len() {
                locals.masks.remove(index);
            }
        });
        if self.masks().len() < count {
            if let Some(at) = selected
                && let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
            {
                tool.selected = if at > index { at - 1 } else { at };
                tool.fresh = false;
                // Another mask takes the place of the deleted one.
                if at == index {
                    tool.picking = false;
                    tool.adding = false;
                }
            }
            self.retire_press();
            result.merge(self.sync_range_map());
        }
        result
    }

    /// Sets a value of the mask `index`; `drag`: the slider is held, ended by [`Self::edit_drag_end`].
    pub fn set_mask_value(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        index: usize,
        value: MaskValue,
        to: i32,
        drag: bool,
    ) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) || !self.is_masking() {
            return ChangeSet::default();
        }
        let gesture = if drag { self.drag_gesture() } else { Gesture::Step };
        self.change_masks(gesture, Held::MaskSlider, |locals| {
            let Some(mask) = locals.masks.get_mut(index) else {
                return;
            };
            let mask = Arc::make_mut(mask);
            match value {
                MaskValue::Tone(at) => {
                    if let (Some(param), Some(field)) = (MASK_PARAMS.get(at), tone_field(&mut mask.tone, at)) {
                        let (min, max) = mask_param_range(*param);
                        *field = to.clamp(min, max);
                    }
                }
                MaskValue::Feather => {
                    if let Shape::Radial { feather, .. } = &mut mask.shape {
                        *feather = to.clamp(0, LOCAL_FEATHER_MAX);
                    }
                }
                MaskValue::Range(which) => {
                    if let Some(range) = &mut mask.range {
                        set_range_value(range, which, to);
                    }
                }
                MaskValue::Tolerance => {
                    if let Some(Range {
                        kind: RangeKind::Color { tolerance, .. },
                        ..
                    }) = &mut mask.range
                    {
                        *tolerance = to.clamp(0, RANGE_VALUE_MAX);
                    }
                }
            }
        })
    }

    /// The selected mask is dragged on the photo. Refused like a slider, and while the screen does not show a picture of
    /// the size the recipe gives. Ended by [`Self::mask_drag_end`].
    pub fn drag_mask(&mut self, photo: &str, folder_epoch: i64, drag: MaskDrag) -> ChangeSet {
        let Some((look, upright)) = self.mask_frame() else {
            return ChangeSet::default();
        };
        let Some((index, _)) = self.selected_mask() else {
            return ChangeSet::default();
        };
        let placing = matches!(drag, MaskDrag::Place { .. });
        if !self.takes_mask_commands(photo, folder_epoch) || placing && !self.mask_tool().is_some_and(|tool| tool.fresh)
        {
            return ChangeSet::default();
        }
        // The drag counts from the press: a step of its own would add it twice. A window that waits to close takes no
        // more moves.
        if self.close_deferred.get() {
            return self.interrupt_drag();
        }
        self.change_masks(Gesture::Drag, Held::MaskShape, |locals| {
            if let Some(mask) = locals.masks.get_mut(index) {
                let mask = Arc::make_mut(mask);
                mask.shape = dragged_shape(&mask.shape, drag, &look, upright);
            }
        })
    }

    /// The settings of the brush, in the Remove tool and while the selected mask of the open tool is a brush mask.
    pub fn brush(&self) -> Option<BrushSettings> {
        if self.is_removing() {
            return Some(self.edit.brush);
        }
        let (_, mask) = self.selected_mask()?;
        matches!(mask.shape, Shape::Brush { .. }).then_some(self.edit.brush)
    }

    /// The brush is held on the selected brush mask: it was pressed at `from` and was at each of `to` since the last
    /// call, as fractions of the picture on screen. The first call of a press begins its stroke, the further ones add to
    /// it; a point closer to the one before it than the renderer draws is left out. Refused like a mask drag. Ended by
    /// [`Self::mask_drag_end`].
    pub fn paint_brush(&mut self, photo: &str, folder_epoch: i64, from: PointD, to: &[PointD]) -> ChangeSet {
        if self.is_removing() {
            return self.paint_removal(photo, folder_epoch, from, to);
        }
        let Some((look, upright)) = self.mask_frame() else {
            return ChangeSet::default();
        };
        let Some((index, mask)) = self.selected_mask() else {
            return ChangeSet::default();
        };
        let Shape::Brush { strokes } = &mask.shape else {
            return ChangeSet::default();
        };
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        if self.close_deferred.get() {
            return self.interrupt_drag();
        }
        // The stroke of this press, when it has begun.
        let current = strokes.last().filter(|_| self.held_by_drag() == Some(Held::MaskShape));
        let settings = self.edit.brush;
        let mut stroke = current.map_or_else(
            || Stroke {
                radius: settings.radius,
                hardness: 100 - settings.softness,
                flow: settings.flow,
                erase: settings.erase,
                points: Vec::new(),
            },
            |stroke| stroke.as_ref().clone(),
        );
        let (stroke_count, point_count) = self
            .edit_recipe()
            .and_then(|recipe| recipe.locals)
            .map_or((0, 0), |locals| brush_load(&locals));
        let room = if current.is_none() && stroke_count >= MAX_BRUSH_STROKES {
            0
        } else {
            MAX_BRUSH_POINTS.saturating_sub(point_count)
        };
        let drawn = stroke.points.len();
        let start = current.is_none().then_some(from);
        let full = append_points(&mut stroke, &look, upright, start, to, room);
        let mut result = ChangeSet::default();
        if stroke.points.len() > drawn {
            let stroke = Arc::new(stroke);
            // The recipe the press began with has no stroke of it yet.
            result = self.change_masks(Gesture::Drag, Held::MaskShape, |locals| {
                if let Some(mask) = locals.masks.get_mut(index)
                    && let Shape::Brush { strokes } = &mut Arc::make_mut(mask).shape
                {
                    strokes.push(stroke);
                }
            });
        }
        if full {
            let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::BrushFull));
            result.merge(self.set_edit_status(text));
        }
        result
    }

    /// A click with the brush: a stroke of one point.
    pub fn dab_brush(&mut self, photo: &str, folder_epoch: i64, at: PointD) -> ChangeSet {
        let mut result = self.paint_brush(photo, folder_epoch, at, &[]);
        result.merge(self.mask_drag_end());
        result
    }

    /// Sets a value of the brush, for the strokes painted from now on.
    pub fn set_brush_value(&mut self, value: BrushValue, to: i32) -> ChangeSet {
        if self.brush().is_none() {
            return ChangeSet::default();
        }
        let brush = &mut self.edit.brush;
        match value {
            BrushValue::Size => brush.radius = to.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX),
            BrushValue::Softness => brush.softness = to.clamp(0, 100),
            BrushValue::Flow => brush.flow = to.clamp(1, 100),
        }
        self.crop_changed()
    }

    /// The brush `steps` sizes larger (below zero: smaller), each about an eighth.
    pub fn resize_brush(&mut self, steps: i32) -> ChangeSet {
        let mut radius = self.edit.brush.radius;
        for _ in 0..steps.unsigned_abs().min(100) {
            let step = (radius / 8).max(50);
            radius = radius
                .saturating_add(step * steps.signum())
                .clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        }
        self.set_brush_value(BrushValue::Size, radius)
    }

    /// Changes between painting and erasing (E).
    pub fn toggle_brush_erase(&mut self) -> ChangeSet {
        if self.brush().is_none() {
            return ChangeSet::default();
        }
        self.edit.brush.erase = !self.edit.brush.erase;
        self.crop_changed()
    }

    /// The drag on the photo ended.
    pub fn mask_drag_end(&mut self) -> ChangeSet {
        self.end_painted_stroke();
        self.settle_placed_mask();
        self.edit_drag_end()
    }

    /// A key ends the drag while the button is still held. The handles count from the press, so what is left of it is
    /// stale.
    pub(super) fn interrupt_mask_drag(&mut self) -> ChangeSet {
        self.end_painted_stroke();
        self.settle_placed_mask();
        self.interrupt_drag()
    }

    /// A mask that was drawn on the photo is placed once.
    fn settle_placed_mask(&mut self) {
        if self.held_by_drag() == Some(Held::MaskShape)
            && let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
        {
            tool.fresh = false;
        }
    }

    /// The list of masks was replaced as a whole: the one that now has the index of an added mask is not to be placed,
    /// and a spot still searched belongs to the old list.
    pub(super) fn forget_fresh_mask(&mut self) {
        self.forget_spot_searches();
        self.drop_blemishes();
        if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
            tool.fresh = false;
        }
    }

    /// Drops the spots that wait for their source.
    pub(super) fn forget_spot_searches(&mut self) {
        if let Some(session) = self.edit.session.as_mut() {
            session.spot_searches.clear();
        }
    }

    /// Shows or hides the red overlay (O).
    pub fn toggle_mask_overlay(&mut self) -> ChangeSet {
        let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) else {
            return ChangeSet::default();
        };
        tool.overlay = !tool.overlay;
        self.crop_changed()
    }

    /// Closes the mask tool; the masks stay. Without the tool nothing happens.
    pub fn close_masks(&mut self) -> ChangeSet {
        if !self.is_masking() {
            return ChangeSet::default();
        }
        let mut result = self.interrupt_drag();
        if let Some(session) = self.edit.session.as_mut() {
            session.masking = None;
            session.spot_searches.clear();
        }
        self.drop_blemishes();
        self.edit.mask_picture.clear();
        result.merge(self.sync_range_map());
        result.merge(self.crop_changed());
        result
    }

    /// A key of the open tool ([`ReviewCommandType::MaskKey`](crate::input::review_command::ReviewCommandType)).
    pub(super) fn apply_mask_key(&mut self, command: ReviewCommand) -> ChangeSet {
        if !self.is_masking() {
            return ChangeSet::default();
        }
        match command {
            ReviewCommand::MASK_SMALLER if self.is_spotting() => self.resize_spot(-1),
            ReviewCommand::MASK_LARGER if self.is_spotting() => self.resize_spot(1),
            ReviewCommand::MASK_SMALLER => self.resize_brush(-1),
            ReviewCommand::MASK_LARGER => self.resize_brush(1),
            ReviewCommand::MASK_ERASE if self.brush().is_some() => self.toggle_brush_erase(),
            // Without a brush E keeps what it does in the workspace.
            ReviewCommand::MASK_ERASE => self.show_view(WorkspaceView::Loupe),
            ReviewCommand::MASK_DELETE if self.is_spotting() => self.delete_current_spot(),
            // In the Remove tool Backspace takes the painting away; a removal is deleted in its row.
            ReviewCommand::MASK_DELETE if self.is_removing() => self.clear_painted(),
            ReviewCommand::MASK_DELETE => {
                let (Some(photo), Some((index, _))) = (self.edit_photo().map(str::to_owned), self.selected_mask())
                else {
                    return ChangeSet::default();
                };
                self.delete_mask(&photo, self.folder_load_epoch, index)
            }
            ReviewCommand::MASK_OVERLAY => self.toggle_mask_overlay(),
            ReviewCommand::MASK_NO_RECYCLE if self.is_spotting() => self.refuse_in_tool(WorkspaceText::SpotNoRecycle),
            ReviewCommand::MASK_NO_RECYCLE if self.is_removing() => self.refuse_in_tool(WorkspaceText::RemoveNoRecycle),
            ReviewCommand::MASK_NO_RECYCLE => self.refuse_in_tool(WorkspaceText::MaskNoRecycle),
            ReviewCommand::MASK_NO_RATING => self.refuse_in_tool(WorkspaceText::MaskNoRating),
            _ => ChangeSet::default(),
        }
    }

    /// Says why the open tool does not take a key.
    pub(super) fn refuse_in_tool(&mut self, refusal: WorkspaceText) -> ChangeSet {
        let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), refusal));
        self.set_edit_status(text)
    }

    /// The spot tool is open.
    pub fn is_spotting(&self) -> bool {
        self.mask_tool().is_some_and(|tool| tool.spots)
    }

    /// The spots of the photo in edit mode; empty outside it and while its recipe is read.
    pub fn spots(&self) -> Vec<Spot> {
        self.edit_recipe()
            .and_then(|recipe| recipe.locals)
            .map(|locals| locals.spots.clone())
            .unwrap_or_default()
    }

    /// The index and the spot the open spot tool acts on. None while blemishes are proposed: the rings of the spots
    /// are hidden then. A spot held by a drag stays selected, so that proposals arriving mid-drag do not drop it.
    pub fn selected_spot(&self) -> Option<(usize, Spot)> {
        let held = matches!(self.held_by_drag(), Some(Held::MaskShape | Held::MaskSlider));
        if !held && !self.blemish_proposals().is_empty() {
            return None;
        }
        let at = self.mask_tool().filter(|tool| tool.spots)?.selected;
        self.spots().get(at).map(|&spot| (at, spot))
    }

    /// The targets and radii of the spots that wait for their source.
    pub fn pending_spots(&self) -> Vec<(Point, i32)> {
        self.edit.session.as_ref().map_or_else(Vec::new, |session| {
            session
                .spot_searches
                .iter()
                .map(|search| (search.target, search.settings.radius))
                .collect()
        })
    }

    /// What the next spot is like.
    pub fn spot_settings(&self) -> SpotSettings {
        self.edit.spot
    }

    /// Test seam: replaces the search for the source of a spot.
    pub fn set_spot_finder(&mut self, finder: SpotFinder) {
        self.edit.spot_finder = finder;
    }

    /// Opens the spot tool on the `photo` and folder load the button was built for, or closes it.
    pub fn toggle_spot_tool(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        if self.is_spotting() {
            return self.close_masks();
        }
        let mut result = self.close_crop();
        result.merge(self.interrupt_mask_drag());
        // No spot is selected on opening: the wheel then chooses the size before the first click.
        result.merge(self.open_mask_tool(NO_SPOT, false, true));
        self.edit.end_notches();
        self.retire_press();
        result
    }

    /// A click on the photo at the fraction `at` of the picture on screen, in the spot tool: on the target of a spot it
    /// selects that one, or lets it go when it is the selected one; anywhere else it places a new one, which appears when
    /// its source is found. Refused like a mask drag, and beyond [`MAX_SPOTS`].
    pub fn place_spot(&mut self, photo: &str, folder_epoch: i64, at: PointD) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) || !self.is_spotting() || self.close_deferred.get() {
            return ChangeSet::default();
        }
        let Some((look, upright)) = self.mask_frame() else {
            return ChangeSet::default();
        };
        let target = spot_point(&look, upright, at);
        let spots = self.spots();
        let mut result = self.interrupt_drag();
        if self.flip_blemish(target, upright) {
            result.merge(self.crop_changed());
            return result;
        }
        if let Some(index) = spot_at(&spots, target, upright) {
            let again = self.selected_spot().is_some_and(|(selected, _)| selected == index);
            if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
                tool.selected = if again { NO_SPOT } else { index };
            }
            self.edit.end_notches();
            self.retire_press();
            result.merge(self.crop_changed());
            return result;
        }
        let pending = self.pending_spots();
        // A second click on a ring that still waits would stack a second spot on it.
        if pending
            .iter()
            .any(|&(waiting, radius)| spot_covers(waiting, radius, target, upright))
        {
            return result;
        }
        if spots.len() + pending.len() >= MAX_SPOTS {
            result.merge(self.spot_status(WorkspaceText::SpotsFull));
            return result;
        }
        let Some(base) = self.presenter.unedited_image() else {
            return result;
        };
        let settings = self.edit.spot;
        let id = self.edit.take_id();
        let cancel = CancelToken::new();
        let Some(session) = self.edit.session.as_mut() else {
            return result;
        };
        session.spot_searches.push(SpotSearch {
            id,
            target,
            settings,
            cancel: cancel.clone(),
        });
        let finder = Arc::clone(&self.edit.spot_finder);
        let reader = self.presenter.develop_planes().reader();
        let inbox = self.inbox.clone();
        self.runner.run(
            SPOT_THREAD,
            Box::new(move || {
                let source = catch_job(
                    || reader.run(|| finder(&base, &look, target, settings.radius, &cancel)),
                    |text| {
                        AppLog::global().error(&format!("The source search of a spot panicked: {text}"), None);
                        None
                    },
                );
                inbox.send(MainEvent::Edit(EditEvent::SpotFound { id, source }));
            }),
        );
        result.merge(self.crop_changed());
        result
    }

    /// A search ended: the spot is added as one step, unless it was dropped meanwhile.
    pub(super) fn on_spot_found(&mut self, id: u64, source: Option<Point>) -> ChangeSet {
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        let Some(at) = session.spot_searches.iter().position(|search| search.id == id) else {
            return ChangeSet::default();
        };
        let search = session.spot_searches.remove(at);
        let (target, settings) = (search.target, search.settings);
        let mut result = self.crop_changed();
        if self.close_deferred.get() {
            return result;
        }
        let Some(source) = source else {
            result.merge(self.spot_status(WorkspaceText::SpotNoSource));
            return result;
        };
        let count = self.spots().len();
        if count >= MAX_SPOTS {
            result.merge(self.spot_status(WorkspaceText::SpotsFull));
            return result;
        }
        let spot = Spot {
            mode: SpotMode::Heal,
            target,
            source,
            radius: settings.radius,
            feather: settings.feather,
            opacity: settings.opacity,
        };
        let add = |locals: &mut Locals| locals.spots.push(spot);
        if self.is_edit_dragging() {
            // The held spot stays the selected one, also where the stored index lay beyond the list.
            let selected = self.mask_tool().map(|tool| tool.selected);
            if let Some(selected) = selected
                && let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
            {
                tool.selected = selected;
            }
            result.merge(self.change_beneath_drag(|recipe| with_locals(recipe, add)));
            return result;
        }
        result.merge(self.change_masks(Gesture::Step, Held::MaskShape, add));
        if self.spots().len() > count {
            if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
                tool.selected = count;
            }
            // The next speck may be pressed already.
            self.retire_selection_press();
        }
        result
    }

    /// Removes the spot `index`, as one step.
    pub fn delete_spot(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        let count = self.spots().len();
        if !self.takes_mask_commands(photo, folder_epoch) || index >= count {
            return ChangeSet::default();
        }
        let selected = self.selected_spot().map(|(at, _)| at);
        let result = self.change_masks(Gesture::Step, Held::MaskShape, |locals| {
            if index < locals.spots.len() {
                locals.spots.remove(index);
            }
        });
        let left = self.spots().len();
        if left < count {
            if let Some(at) = selected
                && let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
            {
                // Deleting the last one of the list selects the one before it.
                tool.selected = if at > index {
                    at - 1
                } else {
                    at.min(left.saturating_sub(1))
                };
            }
            self.retire_press();
        }
        result
    }

    /// Makes the spot `index` heal or clone.
    pub fn set_spot_mode(&mut self, photo: &str, folder_epoch: i64, index: usize, mode: SpotMode) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_spot(Gesture::Step, Held::MaskShape, index, |spot| spot.mode = mode)
    }

    /// Sets a value of the spot `index`, and of the next spot; without an index of the next one only. `drag`: the slider
    /// is held, ended by [`Self::edit_drag_end`].
    pub fn set_spot_value(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        index: Option<usize>,
        value: SpotValue,
        to: i32,
        drag: bool,
    ) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) || !self.is_spotting() {
            return ChangeSet::default();
        }
        let to = match value {
            SpotValue::Size => to.clamp(SPOT_RADIUS_MIN, SPOT_RADIUS_MAX),
            SpotValue::Feather => to.clamp(0, LOCAL_FEATHER_MAX),
            SpotValue::Opacity => to.clamp(1, OPACITY_MAX),
        };
        let next = &mut self.edit.spot;
        match value {
            SpotValue::Size => next.radius = to,
            SpotValue::Feather => next.feather = to,
            SpotValue::Opacity => next.opacity = to,
        }
        let mut result = ChangeSet::default();
        if let Some(index) = index {
            let gesture = if drag { self.drag_gesture() } else { Gesture::Step };
            result = self.change_spot(gesture, Held::MaskSlider, index, |spot| match value {
                SpotValue::Size => spot.radius = to,
                SpotValue::Feather => spot.feather = to,
                SpotValue::Opacity => spot.opacity = to,
            });
        }
        // The ring under the pointer shows the next size also where no spot changed.
        result.merge(self.crop_changed());
        result
    }

    /// The target, or the `source`, of the selected spot is `by` (fractions of the photo shown) from where the drag
    /// began. Ended by [`Self::mask_drag_end`].
    pub fn drag_spot(&mut self, photo: &str, folder_epoch: i64, source: bool, by: PointD) -> ChangeSet {
        let Some((look, upright)) = self.mask_frame() else {
            return ChangeSet::default();
        };
        let Some((index, _)) = self.selected_spot() else {
            return ChangeSet::default();
        };
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        // As a mask drag: it counts from the press.
        if self.close_deferred.get() {
            return self.interrupt_drag();
        }
        self.change_spot(Gesture::Drag, Held::MaskShape, index, |spot| {
            let point = if source { &mut spot.source } else { &mut spot.target };
            *point = moved_spot_point(*point, by, &look, upright);
        })
    }

    /// `[` and `]`, `steps` sizes larger (below zero: smaller): the selected spot, and the next one like it; without a
    /// selected spot, and while a spot waits for its source, the next one only.
    pub fn resize_spot(&mut self, steps: i32) -> ChangeSet {
        self.size_spot(steps, false)
    }

    /// The wheel. Over a handle of the selected spot (`on_spot`) as [`Self::resize_spot`], but the notches that follow
    /// each other are one history step. Elsewhere the user is about to place the next spot: its size changes, and the
    /// selected spot is let go so that the panel and the keys go on from that size.
    pub fn wheel_spot(&mut self, steps: i32, on_spot: bool) -> ChangeSet {
        if !on_spot
            && self.is_spotting()
            && let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut())
        {
            tool.selected = NO_SPOT;
        }
        self.size_spot(steps, true)
    }

    fn size_spot(&mut self, steps: i32, wheel: bool) -> ChangeSet {
        if !self.is_spotting() {
            return ChangeSet::default();
        }
        // While a spot is searched the user is on that one, not on the one selected before it.
        let selected = self.selected_spot().filter(|_| self.pending_spots().is_empty());
        let mut radius = selected.map_or(self.edit.spot.radius, |(_, spot)| spot.radius);
        for _ in 0..steps.unsigned_abs().min(100) {
            radius = stepped_radius(radius, steps);
        }
        let Some((index, _)) = selected else {
            self.edit.spot.radius = radius;
            return self.crop_changed();
        };
        let Some(photo) = self.edit_photo().map(str::to_owned) else {
            return ChangeSet::default();
        };
        if !self.takes_mask_commands(&photo, self.folder_load_epoch) {
            return ChangeSet::default();
        }
        self.edit.spot.radius = radius;
        let gesture = if wheel { Gesture::Notch(index) } else { Gesture::Step };
        let mut result = self.change_spot(gesture, Held::MaskShape, index, |spot| spot.radius = radius);
        result.merge(self.crop_changed());
        result
    }

    /// Backspace: a spot still searched is the newest one, so it goes first; then the selected one.
    fn delete_current_spot(&mut self) -> ChangeSet {
        if self
            .edit
            .session
            .as_mut()
            .is_some_and(|session| session.spot_searches.pop().is_some())
        {
            return self.crop_changed();
        }
        let (Some(photo), Some((index, _))) = (self.edit_photo().map(str::to_owned), self.selected_spot()) else {
            return ChangeSet::default();
        };
        self.delete_spot(&photo, self.folder_load_epoch, index)
    }

    fn change_spot(&mut self, gesture: Gesture, held: Held, index: usize, change: impl FnOnce(&mut Spot)) -> ChangeSet {
        self.change_masks(gesture, held, |locals| {
            if let Some(spot) = locals.spots.get_mut(index) {
                change(spot);
            }
        })
    }

    fn spot_status(&mut self, text: WorkspaceText) -> ChangeSet {
        let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), text));
        self.set_edit_status(text)
    }

    pub(super) fn takes_mask_commands(&self, photo: &str, folder_epoch: i64) -> bool {
        self.workspace_layout_on() && self.takes_commands_for(photo, folder_epoch)
    }

    /// Opens the tool, or moves its selection. The photo is fitted when it opens, so all of it is in reach.
    pub(super) fn open_mask_tool(&mut self, selected: usize, fresh: bool, spots: bool) -> ChangeSet {
        let opens = !self.is_masking();
        // Red or rings hidden in one tool say nothing about another: its painting could not be seen.
        let overlay = self
            .mask_tool()
            .filter(|tool| tool.spots == spots && !tool.removing)
            .is_none_or(|tool| tool.overlay);
        // Another mask leaves picking; the selected one again does not.
        let same = self
            .mask_tool()
            .filter(|tool| !spots && !tool.spots && !tool.removing && tool.selected == selected);
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        session.masking = Some(MaskTool {
            selected,
            overlay,
            fresh,
            spots,
            removing: false,
            picking: same.is_some_and(|tool| tool.picking),
            adding: same.is_some_and(|tool| tool.adding),
        });
        if !spots {
            session.spot_searches.clear();
            session.blemishes = Default::default();
        }
        // With the tool set, so that the picker's hint leaves the status line.
        let mut result = self.close_neutral_pick();
        result.merge(self.close_guided_upright());
        if opens {
            result.merge(self.toggle_fit());
        }
        result.merge(self.sync_range_map());
        result.merge(self.crop_changed());
        result
    }

    fn change_mask(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        index: usize,
        change: impl FnOnce(&mut Mask),
    ) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_masks(Gesture::Step, Held::MaskShape, |locals| {
            if let Some(mask) = locals.masks.get_mut(index) {
                change(Arc::make_mut(mask));
            }
        })
    }

    /// One change of the local adjustments of the recipe; none left means no locals.
    pub(super) fn change_masks(&mut self, gesture: Gesture, held: Held, change: impl FnOnce(&mut Locals)) -> ChangeSet {
        self.change_held(gesture, held, |_, recipe| with_locals(recipe, change))
    }
}
