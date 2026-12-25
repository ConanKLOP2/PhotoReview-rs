//! Rust-only, no C# counterpart: the mask tool of the workspace Develop (the gradient and radial masks of a photo). The
//! masks are part of the recipe, so every change goes the way of the other edit values: one history step per click or
//! drag, saved like them, taken back by Ctrl+Z.

use std::sync::Arc;

use pr_core::edit::local::{LOCAL_FEATHER_MAX, Locals, MAX_MASKS, Mask, MaskTone, Point, Shape};
use pr_core::edit::recipe::EditRecipe;

use super::edit::{Gesture, Held};
use super::state::{ChangeSet, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::input::primitives::PointD;
use crate::input::review_command::ReviewCommand;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::edit::EditParam;
use crate::workspace::panels::mask_overlay::{Picture, dragged_shape};

/// The values of a mask, in the order of its sliders. Each has the name, the range and the unit of the parameter of the
/// whole photo.
pub const MASK_PARAMS: [EditParam; 9] = [
    EditParam::Exposure,
    EditParam::Temperature,
    EditParam::Tint,
    EditParam::Contrast,
    EditParam::Highlights,
    EditParam::Shadows,
    EditParam::Whites,
    EditParam::Blacks,
    EditParam::Saturation,
];

/// What a new mask is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskKind {
    Linear,
    Radial,
}

/// The open mask tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskTool {
    /// The index of the mask the keys, the sliders and the handles act on.
    pub selected: usize,
    /// The selected mask is shown in red over the photo.
    pub overlay: bool,
    /// The selected mask was just added: a drag on the photo places it.
    pub fresh: bool,
}

/// A value of a mask that has a slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskValue {
    /// The index in [`MASK_PARAMS`].
    Tone(usize),
    /// Of a radial mask only.
    Feather,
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
        _ => return None,
    })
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
    };
    Mask {
        on: true,
        invert: false,
        shape,
        tone: MaskTone::default(),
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
        let count = self.masks().len();
        Some(MaskTool {
            selected: tool.selected.min(count.saturating_sub(1)),
            // A reset can drop the added mask: nothing is left to place.
            fresh: tool.fresh && tool.selected < count,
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
        let at = self.mask_tool()?.selected;
        self.masks().get(at).map(|mask| (at, Arc::clone(mask)))
    }

    /// The look of the recipe and the size of the upright photo, while the mask tool is open and the screen shows a
    /// picture of that size: only then does a position on screen say where it lies on the photo.
    pub fn mask_frame(&self) -> Option<(EditLook, (i32, i32))> {
        if !self.is_masking() || self.is_before_shown() {
            return None;
        }
        let look = EditLook::of(&self.edit_recipe()?);
        let (width, height) = self.presenter.uncropped_size()?;
        let shown = (
            self.presenter.current_original_width(),
            self.presenter.current_original_height(),
        );
        (shown == look.size(width, height)).then_some((look, (width, height)))
    }

    /// The red picture of `mask` over the photo of [`Self::mask_frame`]; made anew only when its place changed.
    pub(crate) fn mask_picture(&self, look: &EditLook, upright: (i32, i32), mask: &Mask) -> Option<Picture> {
        self.edit.mask_picture.get(look, upright, mask)
    }

    /// Adds a mask of `kind` on the `photo` and folder load the button was built for, and opens the tool on it. Refused
    /// outside the workspace, for another photo and for a ninth mask.
    pub fn add_mask(&mut self, photo: &str, folder_epoch: i64, kind: MaskKind) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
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
            result.merge(self.open_mask_tool(count, true));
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
        result.merge(self.open_mask_tool(index, fresh));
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

    /// Removes the mask `index`, as one step.
    pub fn delete_mask(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        let count = self.masks().len();
        if !self.takes_mask_commands(photo, folder_epoch) || index >= count {
            return ChangeSet::default();
        }
        let selected = self.mask_tool().map(|tool| tool.selected);
        let result = self.change_masks(Gesture::Step, Held::MaskShape, |locals| {
            if index < locals.masks.len() {
                locals.masks.remove(index);
            }
        });
        if self.masks().len() < count {
            if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
                let at = selected.unwrap_or(0);
                tool.selected = if at > index { at - 1 } else { at };
                tool.fresh = false;
            }
            self.retire_press();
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
                        let (min, max) = param.range();
                        *field = to.clamp(min, max);
                    }
                }
                MaskValue::Feather => {
                    if let Shape::Radial { feather, .. } = &mut mask.shape {
                        *feather = to.clamp(0, LOCAL_FEATHER_MAX);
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

    /// The drag on the photo ended.
    pub fn mask_drag_end(&mut self) -> ChangeSet {
        self.settle_placed_mask();
        self.edit_drag_end()
    }

    /// A key ends the drag while the button is still held. The handles count from the press, so what is left of it is
    /// stale.
    pub(super) fn interrupt_mask_drag(&mut self) -> ChangeSet {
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

    /// The list of masks was replaced as a whole: the one that now has the index of an added mask is not to be placed.
    pub(super) fn forget_fresh_mask(&mut self) {
        if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
            tool.fresh = false;
        }
    }

    /// A slider of the selected mask is held.
    pub(crate) fn is_mask_slider_dragged(&self) -> bool {
        self.held_by_drag() == Some(Held::MaskSlider)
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
        }
        self.edit.mask_picture.clear();
        result.merge(self.crop_changed());
        result
    }

    /// A key of the open tool ([`ReviewCommandType::MaskKey`](crate::input::review_command::ReviewCommandType)).
    pub(super) fn apply_mask_key(&mut self, command: ReviewCommand) -> ChangeSet {
        if !self.is_masking() {
            return ChangeSet::default();
        }
        match command {
            ReviewCommand::MASK_DELETE => {
                let (Some(photo), Some((index, _))) = (self.edit_photo().map(str::to_owned), self.selected_mask())
                else {
                    return ChangeSet::default();
                };
                self.delete_mask(&photo, self.folder_load_epoch, index)
            }
            ReviewCommand::MASK_OVERLAY => self.toggle_mask_overlay(),
            ReviewCommand::MASK_NO_RECYCLE => {
                let text =
                    self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::MaskNoRecycle));
                self.set_edit_status(text)
            }
            _ => ChangeSet::default(),
        }
    }

    fn takes_mask_commands(&self, photo: &str, folder_epoch: i64) -> bool {
        self.workspace_layout_on() && self.takes_commands_for(photo, folder_epoch)
    }

    /// Opens the tool, or moves its selection. The photo is fitted when it opens, so all of it is in reach.
    fn open_mask_tool(&mut self, selected: usize, fresh: bool) -> ChangeSet {
        let opens = !self.is_masking();
        let overlay = self.mask_tool().is_none_or(|tool| tool.overlay);
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        session.masking = Some(MaskTool {
            selected,
            overlay,
            fresh,
        });
        let mut result = if opens { self.toggle_fit() } else { ChangeSet::default() };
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
    fn change_masks(&mut self, gesture: Gesture, held: Held, change: impl FnOnce(&mut Locals)) -> ChangeSet {
        self.change_held(gesture, held, |_, recipe| {
            let mut locals = recipe.locals.as_deref().cloned().unwrap_or_default();
            change(&mut locals);
            EditRecipe {
                locals: (!locals.is_empty()).then(|| Arc::new(locals)),
                ..recipe
            }
        })
    }
}
