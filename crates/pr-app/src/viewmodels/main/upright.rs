//! Rust-only (no C# counterpart): the guided upright tool. Lines drawn on the photo are kept as pixels of the upright
//! photo for the edit session; the recipe changes only on "Done", as one history step.

use pr_core::edit::recipe::{EditRecipe, Perspective};
use pr_imaging::develop::auto_upright::AutoUprightError;
use pr_imaging::develop::upright::{GuideError, GuideLine, Upright, solve};

use super::edit::{Gesture, Held};
use super::state::{ChangeSet, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::input::primitives::PointD;
use crate::input::review_command::ReviewCommand;
use crate::localization::upright_texts::{self, UprightText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::LookField;

/// The most lines, and the shortest one as a share of the long side: those [`solve`] takes.
const MOST_LINES: usize = 4;
const SHORTEST: f64 = 0.05;

/// The tool of one edit session.
#[derive(Debug, Default)]
pub(super) struct Guides {
    open: bool,
    /// The upright size the lines are pixels of.
    size: (i32, i32),
    lines: Vec<GuideLine>,
    /// The end that follows the pointer.
    drag: Option<GuideEnd>,
    /// Why "Done" was refused; gone with the next change of the lines.
    refused: Option<GuideError>,
}

#[derive(Debug, Clone, Copy)]
struct GuideEnd {
    line: usize,
    /// The `to` end of the line, else the `from` end.
    last: bool,
}

impl Guides {
    /// The lines as pixels of an upright photo of `size`.
    fn scaled(&self, size: (i32, i32)) -> Vec<GuideLine> {
        if self.size == size || self.size.0 <= 0 || self.size.1 <= 0 {
            return self.lines.clone();
        }
        let across = f64::from(size.0) / f64::from(self.size.0);
        let down = f64::from(size.1) / f64::from(self.size.1);
        let at = |(x, y): (f64, f64)| (x * across, y * down);
        self.lines
            .iter()
            .map(|line| GuideLine {
                from: at(line.from),
                to: at(line.to),
            })
            .collect()
    }

    /// Ends the drag and drops its line if that is too short; `false` without a drag.
    fn release(&mut self) -> bool {
        let Some(end) = self.drag.take() else {
            return false;
        };
        let shortest = SHORTEST * f64::from(self.size.0.max(self.size.1));
        let short = self
            .lines
            .get(end.line)
            .is_some_and(|line| (line.to.0 - line.from.0).hypot(line.to.1 - line.from.1) < shortest);
        if short {
            self.lines.remove(end.line);
        }
        true
    }

    fn close(&mut self) {
        self.open = false;
        self.release();
        self.refused = None;
    }
}

impl MainViewModel {
    /// The guided upright tool is open.
    pub fn is_guiding(&self) -> bool {
        self.edit.session.as_ref().is_some_and(|session| session.guides.open)
    }

    /// Opens the tool on the `photo` and folder load the button was built for, or closes it without a change. It takes
    /// the place of the crop frame, the mask tool, the neutral point picker and Before. Refused outside the workspace
    /// and like [`Self::edit_drag`].
    pub fn toggle_guided_upright(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.workspace_layout_on() || !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        if self.is_guiding() {
            return self.close_guided_upright();
        }
        let mut result = self.close_crop();
        result.merge(self.close_masks());
        result.merge(self.close_neutral_pick());
        result.merge(self.interrupt_drag());
        result.merge(self.set_before_after(false));
        let Some(recipe) = self.edit_recipe() else {
            return result;
        };
        let Some(session) = self.edit.session.as_mut() else {
            return result;
        };
        session.guides.open = true;
        let screen = self.tool_look(&recipe);
        result.merge(self.show_look(screen));
        // The whole photo must be in reach.
        result.merge(self.toggle_fit());
        result.merge(self.crop_changed());
        result.merge(self.show_edit_status());
        result
    }

    /// Closes the tool; the recipe stays as it was, and the lines stay for this session. Without the tool nothing
    /// happens.
    pub fn close_guided_upright(&mut self) -> ChangeSet {
        if !self.is_guiding() {
            return ChangeSet::default();
        }
        if let Some(session) = self.edit.session.as_mut() {
            session.guides.close();
        }
        let mut result = self.show_look(None);
        result.merge(self.crop_changed());
        result.merge(self.show_edit_status());
        result
    }

    /// The look on screen and the size of the upright photo, while the tool is open and the screen shows a picture of
    /// that look and size: only then does a position on screen say where it lies on the photo.
    pub fn guide_frame(&self) -> Option<(EditLook, (i32, i32))> {
        if !self.is_guiding() {
            return None;
        }
        let shown_look = self.tool_look(&self.edit_recipe()?)?;
        if self.presenter.display_look().as_ref() != Some(&shown_look) {
            return None;
        }
        let look = self.placed_look(shown_look);
        let (width, height) = self.presenter.uncropped_size()?;
        let shown = (
            self.presenter.current_original_width(),
            self.presenter.current_original_height(),
        );
        (shown == look.size(width, height)).then_some((look, (width, height)))
    }

    /// The lines of the session as pixels of an upright photo of `size`.
    pub fn guide_lines(&self, size: (i32, i32)) -> Vec<GuideLine> {
        self.edit
            .session
            .as_ref()
            .map(|session| session.guides.scaled(size))
            .unwrap_or_default()
    }

    /// The pointer is at `to`, having been pressed at `from` (both fractions of the photo as it is shown). The first
    /// move of a press decides what follows it: the end `grab` (the line, and whether it is its second end), or without
    /// one a new line from `from`, which a fifth is not. Ended by [`Self::guide_drag_end`].
    pub fn guide_drag(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        grab: Option<(usize, bool)>,
        from: PointD,
        to: PointD,
    ) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let Some((look, upright)) = self.guide_frame() else {
            return ChangeSet::default();
        };
        let (width, height) = look.size(upright.0, upright.1);
        let on_photo = |at: PointD| {
            look.source_point(
                at.x.clamp(0.0, 1.0) * f64::from(width) - 0.5,
                at.y.clamp(0.0, 1.0) * f64::from(height) - 0.5,
                upright.0,
                upright.1,
            )
        };
        let Some(guides) = self.edit.session.as_mut().map(|session| &mut session.guides) else {
            return ChangeSet::default();
        };
        guides.lines = guides.scaled(upright);
        guides.size = upright;
        let end = match (guides.drag, grab) {
            (Some(held), _) => held,
            (None, Some((line, last))) if line < guides.lines.len() => GuideEnd { line, last },
            (None, _) if guides.lines.len() < MOST_LINES => {
                let start = on_photo(from);
                guides.lines.push(GuideLine { from: start, to: start });
                GuideEnd {
                    line: guides.lines.len() - 1,
                    last: true,
                }
            }
            (None, _) => return ChangeSet::default(),
        };
        let Some(line) = guides.lines.get_mut(end.line) else {
            return ChangeSet::default();
        };
        if end.last {
            line.to = on_photo(to);
        } else {
            line.from = on_photo(to);
        }
        guides.drag = Some(end);
        guides.refused = None;
        self.guides_changed()
    }

    /// The button was released, or the capture was lost: a line that is too short is dropped. Without a drag nothing
    /// happens.
    pub fn guide_drag_end(&mut self) -> ChangeSet {
        let Some(guides) = self.edit.session.as_mut().map(|session| &mut session.guides) else {
            return ChangeSet::default();
        };
        if !guides.release() {
            return ChangeSet::default();
        }
        self.guides_changed()
    }

    /// Takes the last line away (Backspace and the recycle key).
    pub fn remove_last_guide(&mut self) -> ChangeSet {
        self.drop_guides(|lines| {
            lines.pop();
        })
    }

    /// Takes every line away, on the `photo` and folder load the button was built for.
    pub fn clear_guides(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.drop_guides(Vec::clear)
    }

    fn drop_guides(&mut self, take_away: impl FnOnce(&mut Vec<GuideLine>)) -> ChangeSet {
        if !self.is_guiding() {
            return ChangeSet::default();
        }
        if let Some(session) = self.edit.session.as_mut() {
            take_away(&mut session.guides.lines);
            session.guides.release();
            session.guides.refused = None;
        }
        // A press held on the photo is on a line that may be gone.
        self.retire_press();
        self.guides_changed()
    }

    fn guides_changed(&mut self) -> ChangeSet {
        let mut result = self.crop_changed();
        result.merge(self.show_edit_status());
        result
    }

    /// What the lines ask for; `None` without a recipe.
    fn solve_guides(&self) -> Option<Result<Upright, GuideError>> {
        let guides = &self.edit.session.as_ref()?.guides;
        let look = self.placed_look(EditLook::of(&self.edit_recipe()?));
        Some(solve(&guides.lines, &look, guides.size.0, guides.size.1))
    }

    /// The line of the tool, on the panel and on the status line.
    pub fn guide_status(&self) -> String {
        let Some(guides) = self.edit.session.as_ref().map(|session| &session.guides) else {
            return String::new();
        };
        let count = guides.lines.len();
        let text = match guides.refused {
            Some(error) => UprightText::Error(error),
            None if count == 0 => UprightText::Hint,
            None if count == 1 => UprightText::Count(count),
            None => match self.solve_guides() {
                Some(Err(error)) => UprightText::Error(error),
                Some(Ok(_)) | None => UprightText::Count(count),
            },
        };
        self.with_ctx(|ctx| upright_texts::text_for(ctx.texts.code(), text))
    }

    /// "Done" and Enter: writes the values the lines ask for as one history step and closes the tool. Lines that give
    /// none keep it open with the reason; without a line it only closes.
    pub fn finish_guided_upright(&mut self) -> ChangeSet {
        if !self.is_guiding() || !self.deferred.is_empty() || self.edit_recipe().is_none() {
            return ChangeSet::default();
        }
        if self
            .edit
            .session
            .as_ref()
            .is_none_or(|session| session.guides.lines.is_empty())
        {
            return self.close_guided_upright();
        }
        // Rust-only (multi-select): the running write of many photos must not be overtaken.
        if self.batch_edit_running() {
            return self.show_operation_busy();
        }
        let found = match self.solve_guides() {
            Some(Ok(found)) => found,
            Some(Err(error)) => {
                if let Some(session) = self.edit.session.as_mut() {
                    session.guides.refused = Some(error);
                }
                return self.guides_changed();
            }
            None => return ChangeSet::default(),
        };
        if let Some(session) = self.edit.session.as_mut() {
            session.guides.close();
        }
        let mut result = self.change_held(Gesture::Step, Held::Look(LookField::PerspVertical), move |_, recipe| {
            with_upright(recipe, found)
        });
        // Values that change nothing leave the look of the tool on screen.
        result.merge(self.show_look(None));
        result.merge(self.guides_changed());
        result
    }

    /// Why an automatic upright changed nothing, on the status line.
    pub(super) fn show_upright_refusal(&mut self, error: AutoUprightError) -> ChangeSet {
        let text = match error {
            AutoUprightError::Weak => UprightText::AutoWeak,
            AutoUprightError::Straight => UprightText::AutoStraight,
            AutoUprightError::Unreadable => UprightText::AutoUnreadable,
            // Only the answer of a job that was given up, which is not read.
            AutoUprightError::Canceled => return ChangeSet::default(),
        };
        let text = self.with_ctx(|ctx| upright_texts::text_for(ctx.texts.code(), text));
        self.set_edit_status(text)
    }

    /// A key of the open tool ([`ReviewCommandType::GuideKey`](crate::input::review_command::ReviewCommandType)).
    pub(super) fn apply_guide_key(&mut self, command: ReviewCommand) -> ChangeSet {
        if !self.is_guiding() {
            return ChangeSet::default();
        }
        match command {
            ReviewCommand::GUIDE_DELETE => self.remove_last_guide(),
            ReviewCommand::GUIDE_DONE => self.finish_guided_upright(),
            ReviewCommand::GUIDE_NO_RATING => self.refuse_in_tool(WorkspaceText::MaskNoRating),
            _ => ChangeSet::default(),
        }
    }
}

pub(super) fn with_upright(mut recipe: EditRecipe, found: Upright) -> EditRecipe {
    recipe.geometry.perspective = Perspective {
        vertical: found.vertical,
        horizontal: found.horizontal,
        focal: found.focal,
        ..recipe.geometry.perspective
    };
    recipe.geometry.straighten = found.straighten;
    recipe.clamped()
}
