//! Rust-only (no C# counterpart): the tone curve as the workspace draws it, i.e. its tab, the selected point and what
//! the mouse does to the points. Positions on the graph and the reach of the pointer are ten-thousandths of its side.
//! A drag is one history step; every move of it starts from the recipe it began with.

use pr_core::edit::recipe::{CURVE_MIN_GAP, CURVE_POINTS_MAX, CURVE_UNIT, EditRecipe};

use super::edit::{Gesture, Held};
use super::state::{ChangeSet, MainViewModel};
use crate::input::shortcut_router::WorkspaceKeys;
use crate::localization::curve_texts::{self, CurveText};
use crate::viewmodels::edit::{CurveChannel, CurvePoint, EditParam};

/// What a drag of the graph holds, as found where it began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CurveGrab {
    /// The point with this index.
    Point(usize),
    /// A point added here.
    New(CurvePoint),
}

/// The input, percent, of the value of the older curve that `param` is, when drawn points have taken its place.
pub(super) fn points_percent(param: EditParam, recipe: &EditRecipe) -> Option<u32> {
    let percent = match param {
        EditParam::CurveLow => 25,
        EditParam::CurveMiddle => 50,
        EditParam::CurveHigh => 75,
        _ => return None,
    };
    recipe
        .develop
        .curves
        .as_ref()
        .is_some_and(|curves| !curves.all.is_empty())
        .then_some(percent)
}

/// The point of `points` within `reach` of `at` on both axes, the nearest one.
fn hit(points: &[CurvePoint], at: CurvePoint, reach: CurvePoint) -> Option<usize> {
    points
        .iter()
        .enumerate()
        .filter(|(_, point)| point.0.abs_diff(at.0) <= reach.0 && point.1.abs_diff(at.1) <= reach.1)
        .min_by_key(|(_, point)| {
            let (across, down) = (u64::from(point.0.abs_diff(at.0)), u64::from(point.1.abs_diff(at.1)));
            across * across + down * down
        })
        .map(|(index, _)| index)
}

/// `points` with `at` among them, and its index; `None` when the curve is full or a point has about this input.
fn inserted(mut points: Vec<CurvePoint>, at: CurvePoint) -> Option<(Vec<CurvePoint>, usize)> {
    if points.len() >= CURVE_POINTS_MAX || points.iter().any(|point| point.0.abs_diff(at.0) < CURVE_MIN_GAP) {
        return None;
    }
    let index = points.partition_point(|point| point.0 < at.0);
    points.insert(index, at);
    Some((points, index))
}

/// `points` with what `grab` holds moved to `at`, and where it is now: it stays between its neighbours.
fn dragged(points: Vec<CurvePoint>, grab: CurveGrab, at: CurvePoint) -> Option<(Vec<CurvePoint>, CurvePoint)> {
    let (mut points, index) = match grab {
        CurveGrab::Point(index) => (points, index),
        CurveGrab::New(from) => inserted(points, from)?,
    };
    let low = index
        .checked_sub(1)
        .and_then(|before| points.get(before))
        .map_or(0, |point| point.0.saturating_add(CURVE_MIN_GAP));
    let high = points
        .get(index.saturating_add(1))
        .map_or(CURVE_UNIT, |point| point.0.saturating_sub(CURVE_MIN_GAP));
    let to = (at.0.max(low).min(high), at.1.min(CURVE_UNIT));
    *points.get_mut(index)? = to;
    Some((points, to))
}

impl MainViewModel {
    /// The tab of the tone curve; all channels outside edit mode.
    pub fn curve_channel(&self) -> CurveChannel {
        self.edit
            .session
            .as_ref()
            .map_or(CurveChannel::All, |session| session.curve_channel)
    }

    /// The point selected last and its channel; it counts only while the channel has exactly that point.
    pub fn curve_selection(&self) -> Option<(CurveChannel, CurvePoint)> {
        self.edit.session.as_ref().and_then(|session| session.curve_selected)
    }

    /// The graph shows a selected point, so the recycle key is about that point.
    pub fn curve_point_armed(&self) -> bool {
        matches!(
            self.workspace_keys(),
            WorkspaceKeys::Develop | WorkspaceKeys::Crop | WorkspaceKeys::Pick
        ) && !self.is_before_shown()
            && self.selected_curve_point().is_some()
    }

    /// The index of the selected point on the shown channel, and how many points that has.
    fn selected_curve_point(&self) -> Option<(usize, usize)> {
        let (channel, selected) = self.curve_selection()?;
        if channel != self.curve_channel() {
            return None;
        }
        let points = channel.points(&self.edit_recipe()?.develop);
        let index = points.iter().position(|&point| point == selected)?;
        Some((index, points.len()))
    }

    /// The recycle key with a selected point. An end point stays, and the status line says so.
    pub(super) fn curve_delete_key(&mut self) -> ChangeSet {
        if !self.curve_point_armed() {
            return ChangeSet::default();
        }
        let Some((index, count)) = self.selected_curve_point() else {
            return ChangeSet::default();
        };
        if index == 0 || index.saturating_add(1) >= count {
            let text = self.with_ctx(|ctx| curve_texts::text_for(ctx.texts.code(), CurveText::EndPointStays));
            return self.set_edit_status(text);
        }
        let Some(photo) = self.edit_photo().map(str::to_owned) else {
            return ChangeSet::default();
        };
        self.curve_delete_selected(&photo, self.folder_load_epoch)
    }

    /// Forgets the selected point; true when there was one.
    pub(super) fn drop_curve_selection(&mut self) -> bool {
        let dropped = self
            .edit
            .session
            .as_mut()
            .and_then(|session| session.curve_selected.take())
            .is_some();
        if dropped {
            // The graph is drawn without its mark.
            self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        }
        dropped
    }

    /// The panel of the curve is not on screen: a point selected on it takes no key any more.
    pub(crate) fn curve_panel_hidden(&mut self) -> ChangeSet {
        if self.drop_curve_selection() {
            self.crop_changed()
        } else {
            ChangeSet::default()
        }
    }

    /// Shows the tab of `channel`; the recipe stays.
    pub fn curve_choose(&mut self, photo: &str, folder_epoch: i64, channel: CurveChannel) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) || self.curve_channel() == channel {
            return ChangeSet::default();
        }
        let mut result = self.interrupt_drag();
        if let Some(session) = self.edit.session.as_mut() {
            session.curve_channel = channel;
            session.curve_selected = None;
        }
        result.merge(self.crop_changed());
        result
    }

    /// A click on the graph: selects the point there, or adds one there and selects it.
    pub fn curve_click(&mut self, photo: &str, folder_epoch: i64, at: CurvePoint, reach: CurvePoint) -> ChangeSet {
        let Some((channel, points)) = self.curve_under_pointer(photo, folder_epoch) else {
            return ChangeSet::default();
        };
        if let Some(&point) = hit(&points, at, reach).and_then(|index| points.get(index)) {
            return self.curve_select(channel, point);
        }
        let Some((points, _)) = inserted(points, at) else {
            return ChangeSet::default();
        };
        let mut result = self.curve_step(channel, points);
        result.merge(self.curve_select(channel, at));
        result
    }

    /// The press on the graph at `from` is dragged to `at`; [`Self::curve_drag_end`] ends it.
    pub fn curve_drag(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        from: CurvePoint,
        at: CurvePoint,
        reach: CurvePoint,
    ) -> ChangeSet {
        let Some((channel, points)) = self.curve_under_pointer(photo, folder_epoch) else {
            return ChangeSet::default();
        };
        // Steps of their own would add a point at every move. A window that waits to close takes no more moves.
        if self.close_deferred.get() {
            return self.interrupt_drag();
        }
        let grab = match self.held_by_drag() {
            Some(Held::Curve { channel: of, grab }) if of == channel => grab,
            _ => hit(&points, from, reach).map_or(CurveGrab::New(from), CurveGrab::Point),
        };
        let mut moved = None;
        let mut result = self.change_held(Gesture::Drag, Held::Curve { channel, grab }, |_, recipe| {
            let points = channel.points(&recipe.develop);
            match dragged(points, grab, at) {
                Some((points, to)) => {
                    moved = Some(to);
                    channel.with_points(recipe, points)
                }
                None => recipe,
            }
        });
        if let Some(point) = moved {
            result.merge(self.curve_select(channel, point));
        }
        result
    }

    /// The drag of the graph ended, at `at` when the release has a position.
    pub fn curve_drag_end(&mut self, photo: &str, folder_epoch: i64, at: Option<CurvePoint>) -> ChangeSet {
        let held = matches!(self.held_by_drag(), Some(Held::Curve { .. }));
        let mut result = match at {
            // What is held is known: where it was pressed says nothing any more.
            Some(at) if held => self.curve_drag(photo, folder_epoch, at, at, (0, 0)),
            _ => ChangeSet::default(),
        };
        result.merge(self.edit_drag_end());
        result
    }

    /// Deletes the point at `at` (a right click); the two ends stay.
    pub fn curve_delete(&mut self, photo: &str, folder_epoch: i64, at: CurvePoint, reach: CurvePoint) -> ChangeSet {
        let Some((channel, points)) = self.curve_under_pointer(photo, folder_epoch) else {
            return ChangeSet::default();
        };
        match hit(&points, at, reach) {
            Some(index) => self.curve_remove(channel, points, index),
            None => ChangeSet::default(),
        }
    }

    /// Deletes the selected point; the two ends stay.
    pub fn curve_delete_selected(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        let Some((channel, points)) = self.curve_now(photo, folder_epoch) else {
            return ChangeSet::default();
        };
        let selected = self.curve_selection().filter(|&(of, _)| of == channel);
        let index = selected.and_then(|(_, selected)| points.iter().position(|&point| point == selected));
        match index {
            Some(index) => self.curve_remove(channel, points, index),
            None => ChangeSet::default(),
        }
    }

    /// Takes the curve of the shown channel away.
    pub fn curve_reset_channel(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        let Some((channel, _)) = self.curve_now(photo, folder_epoch) else {
            return ChangeSet::default();
        };
        self.curve_step(channel, Vec::new())
    }

    /// A double click on the graph: [`Self::curve_reset_channel`], refused during Before, where the graph shows no
    /// curve. The first click of the two keeps its own step (it may have added a point).
    pub fn curve_double_click(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if self.is_before_shown() {
            return ChangeSet::default();
        }
        self.curve_reset_channel(photo, folder_epoch)
    }

    /// Takes every curve away, the older one included, as one step.
    pub fn curve_reset(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        let Some((channel, _)) = self.curve_now(photo, folder_epoch) else {
            return ChangeSet::default();
        };
        let held = Held::Curve {
            channel,
            grab: CurveGrab::Point(0),
        };
        self.change_held(Gesture::Step, held, |_, mut recipe| {
            recipe.develop.curve = [0; 3];
            recipe.develop.curves = None;
            recipe.clamped()
        })
    }

    /// The shown channel and its points, for a command on the graph of `photo` that is not refused.
    fn curve_now(&self, photo: &str, folder_epoch: i64) -> Option<(CurveChannel, Vec<CurvePoint>)> {
        if !self.takes_commands_for(photo, folder_epoch) {
            return None;
        }
        let recipe = self.edit_recipe()?;
        let channel = self.curve_channel();
        Some((channel, channel.points(&recipe.develop)))
    }

    /// [`Self::curve_now`] for the pointer on the graph. Before draws it without the points, so there is none to take.
    fn curve_under_pointer(&self, photo: &str, folder_epoch: i64) -> Option<(CurveChannel, Vec<CurvePoint>)> {
        if self.is_before_shown() {
            return None;
        }
        self.curve_now(photo, folder_epoch)
    }

    fn curve_select(&mut self, channel: CurveChannel, point: CurvePoint) -> ChangeSet {
        if let Some(session) = self.edit.session.as_mut() {
            session.curve_selected = Some((channel, point));
        }
        self.crop_changed()
    }

    /// `points` as the curve of `channel`, as one step.
    fn curve_step(&mut self, channel: CurveChannel, points: Vec<CurvePoint>) -> ChangeSet {
        // Only a drag keeps what it holds.
        let held = Held::Curve {
            channel,
            grab: CurveGrab::Point(0),
        };
        self.change_held(Gesture::Step, held, move |_, recipe| {
            channel.with_points(recipe, points)
        })
    }

    fn curve_remove(&mut self, channel: CurveChannel, mut points: Vec<CurvePoint>, index: usize) -> ChangeSet {
        if index == 0 || index.saturating_add(1) >= points.len() {
            return ChangeSet::default();
        }
        points.remove(index);
        self.curve_step(channel, points)
    }
}
