//! Rust-only (no C# counterpart): the selected mask on the photo while the mask tool is open: its red picture, its lines
//! and its handles, and where a drag of them puts it. Positions go between screen and photo only through
//! [`EditLook::point_map`], one map for all the positions of a set. The window paints it; its items are invisible. The
//! picture is drawn over the photo and is no part of its look, so an export never has it.
//!
//! In the spot tool it shows the rings of the spots instead: a click places or selects one, also on a handle, and a drag
//! of the handles of the selected one moves its target and its source. While blemishes are proposed their rings take
//! the place of those of the spots, and the ones left out are small crosses.
//!
//! The red picture of a mask with a range waits for the map of the photo's colours
//! ([`crate::viewmodels::main`], `range_map`). It keeps the shape weight, the colour and the range weight of every pixel
//! apart, so that a range slider weighs the colours anew and a drag of the shape only the shape.
//!
//! While colours are picked for a colour range, a click on the photo picks one ([`picked_color`]); the handles are
//! hidden and nothing is painted.
//!
//! A brush mask has no handles, and neither has the Remove tool: the photo is painted on. Every position of a drag counts, so the moves of one frame are
//! handed over together ([`Action::absorb`]).

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use pr_core::edit::local::{
    LOCALS_SCALE, MASK_RADIUS_MAX, Mask, POINT_MAX, POINT_MIN, Point, Range, RangeKind, Shape, Spot,
};
use pr_core::edit::recipe::RawRecipe;
use pr_imaging::develop::PointMap;
use pr_imaging::develop::mask::{BrushRaster, MaskWeight};
use pr_imaging::develop::range::{RangeMap, range_weight};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

use crate::coordinators::develop::EditLook;
use crate::input::primitives::{PointD, RectD};
use crate::viewmodels::main::{ChangeSet, HeldRangeMap, MainViewModel, MaskDrag, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::Target;
use crate::workspace::scene::ItemKind;

/// Half the side of the square that takes a handle, DIP.
const GRIP: f64 = 12.0;
/// The long side of the red picture at most.
pub const PICTURE_SIDE: i32 = 512;
/// Pixels of the picture between two positions that are mapped to the photo; the others are interpolated.
const MAP_STEP: usize = 16;
/// How far the turning handle lies beyond the radius, as a share of the photo's long side.
const TURN_ARM: f64 = 0.08;
/// The smallest radius a drag leaves: the handles of a radial mask stay apart.
const MIN_RADIUS: i32 = LOCALS_SCALE / 100;
/// Pieces of a straight line and of a ring: under a lens correction they are not straight on screen.
const LINE_PIECES: u32 = 16;
const RING_PIECES: u32 = 72;
/// Pieces of the ring of a spot; one more than the spots of a photo are drawn at most.
const SPOT_PIECES: u32 = 24;
/// The item code of the photo; a handle has its place in [`MaskHandle::ALL`] above it.
const AREA_CODE: u32 = 0;

/// A point of a mask that can be dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskHandle {
    /// The full end of a gradient.
    From,
    /// The end of a gradient where nothing is changed.
    To,
    /// Moves a whole gradient.
    Middle,
    /// Moves a radial mask.
    Center,
    Left,
    Right,
    Top,
    Bottom,
    /// Turns a radial mask.
    Turn,
    /// Moves what the selected spot copies from.
    SpotSource,
    /// Moves the selected spot.
    SpotTarget,
}

impl MaskHandle {
    pub const ALL: [Self; 11] = [
        Self::From,
        Self::To,
        Self::Middle,
        Self::Center,
        Self::Left,
        Self::Right,
        Self::Top,
        Self::Bottom,
        Self::Turn,
        Self::SpotSource,
        Self::SpotTarget,
    ];

    /// The handles of `shape`; where two overlap, the later one is on top. The one that moves a mask lies above the
    /// ones that resize it, so a small mask can still be moved.
    pub fn of(shape: &Shape) -> &'static [Self] {
        match shape {
            Shape::Linear { .. } => &[Self::From, Self::To, Self::Middle],
            Shape::Radial { .. } => &[
                Self::Left,
                Self::Right,
                Self::Top,
                Self::Bottom,
                Self::Center,
                Self::Turn,
            ],
            Shape::Brush { .. } | Shape::All | Shape::Picture(_) => &[],
        }
    }

    fn code(self) -> u32 {
        (AREA_CODE + 1..)
            .zip(Self::ALL)
            .find_map(|(code, other)| (other == self).then_some(code))
            .unwrap_or(AREA_CODE)
    }
}

/// A stored position in pixels of the upright `size`, a whole number being the centre of a pixel.
fn place(point: Point, size: (i32, i32)) -> (f64, f64) {
    let along = |value: i32, side: i32| f64::from(value) * f64::from(side.max(1)) / f64::from(LOCALS_SCALE) - 0.5;
    (along(point.x, size.0), along(point.y, size.1))
}

/// The inverse of [`place`], kept inside the range of a stored position.
fn stored(position: (f64, f64), size: (i32, i32)) -> Point {
    let along = |value: f64, side: i32| {
        let parts = ((value + 0.5) * f64::from(LOCALS_SCALE) / f64::from(side.max(1))).round();
        // Clamped to the stored range first, so the cast is exact (a NaN becomes 0).
        parts.clamp(f64::from(POINT_MIN), f64::from(POINT_MAX)) as i32
    };
    Point {
        x: along(position.0, size.0),
        y: along(position.1, size.1),
    }
}

fn long_side(size: (i32, i32)) -> f64 {
    f64::from(size.0.max(size.1).max(1))
}

/// A length in pixels as a stored radius.
fn radius(pixels: f64, size: (i32, i32)) -> i32 {
    let parts = (pixels.abs() * f64::from(LOCALS_SCALE) / long_side(size)).round();
    parts.clamp(f64::from(MIN_RADIUS), f64::from(MASK_RADIUS_MAX)) as i32
}

/// The centre, the unit vectors of the two axes and the radii, in pixels, of a radial `shape`.
struct Ellipse {
    center: (f64, f64),
    across: (f64, f64),
    down: (f64, f64),
    radii: (f64, f64),
}

impl Ellipse {
    fn of(shape: &Shape, size: (i32, i32)) -> Option<Self> {
        let Shape::Radial {
            center, rx, ry, angle, ..
        } = *shape
        else {
            return None;
        };
        let (sin, cos) = (f64::from(angle) / 100.0).to_radians().sin_cos();
        let pixels = |value: i32| f64::from(value) * long_side(size) / f64::from(LOCALS_SCALE);
        Some(Self {
            center: place(center, size),
            across: (cos, sin),
            down: (-sin, cos),
            radii: (pixels(rx), pixels(ry)),
        })
    }

    /// The point `x` pixels along the first axis and `y` along the second one.
    fn at(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.center.0 + self.across.0 * x + self.down.0 * y,
            self.center.1 + self.across.1 * x + self.down.1 * y,
        )
    }
}

/// Where `handle` of `shape` lies on the upright photo of `size`; `None` for a handle of another shape.
pub fn handle_position(shape: &Shape, handle: MaskHandle, size: (i32, i32)) -> Option<(f64, f64)> {
    if let Shape::Linear { from, to } = *shape {
        let (from, to) = (place(from, size), place(to, size));
        return match handle {
            MaskHandle::From => Some(from),
            MaskHandle::To => Some(to),
            MaskHandle::Middle => Some(((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0)),
            _ => None,
        };
    }
    let ellipse = Ellipse::of(shape, size)?;
    let (rx, ry) = ellipse.radii;
    Some(match handle {
        MaskHandle::Center => ellipse.center,
        MaskHandle::Left => ellipse.at(-rx, 0.0),
        MaskHandle::Right => ellipse.at(rx, 0.0),
        MaskHandle::Top => ellipse.at(0.0, -ry),
        MaskHandle::Bottom => ellipse.at(0.0, ry),
        MaskHandle::Turn => ellipse.at(0.0, -ry - TURN_ARM * long_side(size)),
        _ => return None,
    })
}

/// Where `handle` of `shape` is drawn and pressed, as a fraction of the shown photo; `None` for a handle of another
/// shape.
pub fn handle_on_screen(shape: &Shape, handle: MaskHandle, look: &EditLook, upright: (i32, i32)) -> Option<PointD> {
    Screen::new(look, upright).handle(shape, handle)
}

/// `shape` with `handle` at the position `at` of the upright photo of `size`.
pub fn moved_handle(shape: &Shape, handle: MaskHandle, at: (f64, f64), size: (i32, i32)) -> Shape {
    let mut next = shape.clone();
    let ellipse = Ellipse::of(shape, size);
    match &mut next {
        Shape::Linear { from, to } => match handle {
            MaskHandle::From => *from = stored(at, size),
            MaskHandle::To => *to = stored(at, size),
            MaskHandle::Middle => {
                let (start, end) = (place(*from, size), place(*to, size));
                let by = (at.0 - (start.0 + end.0) / 2.0, at.1 - (start.1 + end.1) / 2.0);
                *from = stored((start.0 + by.0, start.1 + by.1), size);
                *to = stored((end.0 + by.0, end.1 + by.1), size);
            }
            _ => {}
        },
        Shape::Radial {
            center, rx, ry, angle, ..
        } => {
            let Some(ellipse) = ellipse else {
                return next;
            };
            let from_centre = (at.0 - ellipse.center.0, at.1 - ellipse.center.1);
            let along = |axis: (f64, f64)| from_centre.0 * axis.0 + from_centre.1 * axis.1;
            match handle {
                MaskHandle::Center => *center = stored(at, size),
                MaskHandle::Left | MaskHandle::Right => *rx = radius(along(ellipse.across), size),
                MaskHandle::Top | MaskHandle::Bottom => *ry = radius(along(ellipse.down), size),
                MaskHandle::Turn if from_centre != (0.0, 0.0) => {
                    // The handle lies against the second axis, so this is its angle from "up".
                    let turned = from_centre.0.atan2(-from_centre.1).to_degrees() * 100.0;
                    // `atan2` is within half a turn either way, the range of the stored angle.
                    *angle = turned.round() as i32;
                }
                _ => {}
            }
        }
        Shape::Brush { .. } | Shape::All | Shape::Picture(_) => {}
    }
    next
}

/// A new place of `shape` drawn from `from` to `to`: the two ends of a gradient, or the centre and a corner of a radial
/// mask, which is then upright.
fn placed(shape: &Shape, from: (f64, f64), to: (f64, f64), size: (i32, i32)) -> Shape {
    match *shape {
        Shape::Linear { .. } => Shape::Linear {
            from: stored(from, size),
            to: stored(to, size),
        },
        Shape::Radial { feather, .. } => Shape::Radial {
            center: stored(from, size),
            rx: radius(to.0 - from.0, size),
            ry: radius(to.1 - from.1, size),
            angle: 0,
            feather,
        },
        Shape::Brush { .. } | Shape::All | Shape::Picture(_) => shape.clone(),
    }
}

/// Places of the upright photo on the photo shown with a look, and back. One is made for a whole set of positions.
struct Screen {
    map: PointMap,
    /// The size of the shown photo.
    shown: (i32, i32),
    upright: (i32, i32),
}

impl Screen {
    fn new(look: &EditLook, upright: (i32, i32)) -> Self {
        Self {
            map: look.point_map(upright.0, upright.1),
            shown: look.size(upright.0, upright.1),
            upright,
        }
    }

    /// The fraction of the shown photo at which the position `at` of the upright photo appears.
    fn shown_at(&self, at: (f64, f64)) -> PointD {
        let (width, height) = self.shown;
        let (x, y) = self.map.shown(at.0, at.1);
        PointD {
            x: (x + 0.5) / f64::from(width.max(1)),
            y: (y + 0.5) / f64::from(height.max(1)),
        }
    }

    /// The position of the upright photo under the fraction `at` of the shown photo.
    fn source_at(&self, at: PointD) -> (f64, f64) {
        let (width, height) = self.shown;
        self.map
            .source(at.x * f64::from(width) - 0.5, at.y * f64::from(height) - 0.5)
    }

    /// The stored position under the fraction `at` of the shown photo.
    fn point_at(&self, at: PointD) -> Point {
        stored(self.source_at(at), self.upright)
    }

    /// The turning handle: how far along the second axis from the centre it lies, in pixels, and the fraction of the
    /// shown photo there. It leaves its outer place when that is off the photo, where it could not be pressed.
    fn turn(&self, shape: &Shape) -> Option<(f64, PointD)> {
        let ellipse = Ellipse::of(shape, self.upright)?;
        let (ry, arm) = (ellipse.radii.1, TURN_ARM * long_side(self.upright));
        let place_at = |along: f64| (along, self.shown_at(ellipse.at(0.0, along)));
        let inside = |&(_, at): &(f64, PointD)| (0.0..=1.0).contains(&at.x) && (0.0..=1.0).contains(&at.y);
        let outer = place_at(-ry - arm);
        // The other end of the axis turns the same ellipse; after it, places inside the ring that are clear of the
        // centre.
        let others = [ry + arm, -(ry - arm).max(arm), -arm, arm];
        let found = std::iter::once(outer)
            .chain(others.into_iter().map(place_at))
            .find(inside);
        Some(found.unwrap_or(outer))
    }

    /// [`handle_on_screen`].
    fn handle(&self, shape: &Shape, handle: MaskHandle) -> Option<PointD> {
        if handle == MaskHandle::Turn {
            return self.turn(shape).map(|(_, at)| at);
        }
        handle_position(shape, handle, self.upright).map(|at| self.shown_at(at))
    }
}

/// The colour, red first, that a click at the fraction `at` of the shown photo picks: the mean of 3 x 3 pixels of the
/// map around it, so one noisy pixel does not decide.
pub fn picked_color(look: &EditLook, upright: (i32, i32), map: &RangeMap, at: PointD) -> [u8; 3] {
    let (x, y) = Screen::new(look, upright).source_at(at);
    let (wide, high) = map.size();
    // One pixel of the map in pixels of the photo. A map is at most 2048 pixels on a side.
    let step = (
        f64::from(upright.0.max(1)) / wide.max(1) as f64,
        f64::from(upright.1.max(1)) / high.max(1) as f64,
    );
    let mut sum = [0_u32; 3];
    for down in [-1.0, 0.0, 1.0] {
        for across in [-1.0, 0.0, 1.0] {
            let color = map.range_color_at(x + across * step.0, y + down * step.1, upright);
            for (total, value) in sum.iter_mut().zip(color) {
                *total += u32::from(value);
            }
        }
    }
    // The mean of bytes is a byte.
    sum.map(|total| u8::try_from((total + 4) / 9).unwrap_or(u8::MAX))
}

/// The stored position under the fraction `at` of the shown photo.
pub fn spot_point(look: &EditLook, upright: (i32, i32), at: PointD) -> Point {
    Screen::new(look, upright).point_at(at)
}

/// The fraction of the shown photo at which a point of a spot appears; made once for many points.
pub fn shown_spot_points(look: &EditLook, upright: (i32, i32)) -> impl Fn(Point) -> PointD {
    let screen = Screen::new(look, upright);
    move |point| screen.shown_at(place(point, screen.upright))
}

/// `point` of a spot moved by `by`, in fractions of the shown photo.
pub fn moved_spot_point(point: Point, by: PointD, look: &EditLook, upright: (i32, i32)) -> Point {
    let screen = Screen::new(look, upright);
    let shown = screen.shown_at(place(point, upright));
    let to = PointD {
        x: shown.x + by.x,
        y: shown.y + by.y,
    };
    screen.point_at(to)
}

/// A radius of a spot in pixels of the upright photo, at least one as the renderer draws it.
fn spot_radius(radius: i32, size: (i32, i32)) -> f64 {
    (long_side(size) * f64::from(radius) / f64::from(LOCALS_SCALE)).max(1.0)
}

/// The spot whose target covers `at`; of several the last one, which is on top.
pub fn spot_at(spots: &[Spot], at: Point, upright: (i32, i32)) -> Option<usize> {
    spots
        .iter()
        .rposition(|spot| spot_covers(spot.target, spot.radius, at, upright))
}

/// The circle of a spot of `radius` at `centre` covers `at`.
pub fn spot_covers(centre: Point, radius: i32, at: Point, upright: (i32, i32)) -> bool {
    let (at, centre) = (place(at, upright), place(centre, upright));
    (at.0 - centre.0).hypot(at.1 - centre.1) <= spot_radius(radius, upright)
}

/// The circle of a spot of `radius` at `centre`, as pieces between fractions of the shown photo.
fn spot_ring(out: &mut Vec<(PointD, PointD)>, centre: Point, radius: i32, screen: &Screen) {
    let (x, y) = place(centre, screen.upright);
    let radius = spot_radius(radius, screen.upright);
    let point = |piece: u32| {
        let (sin, cos) = (f64::from(piece) / f64::from(SPOT_PIECES) * std::f64::consts::TAU).sin_cos();
        screen.shown_at((x + radius * cos, y + radius * sin))
    };
    out.extend((0..SPOT_PIECES).map(|piece| (point(piece), point(piece + 1))));
}

/// A small cross at the centre of a circle of a spot of `radius`.
fn spot_cross(out: &mut Vec<(PointD, PointD)>, centre: Point, radius: i32, screen: &Screen) {
    let (x, y) = place(centre, screen.upright);
    let arm = spot_radius(radius, screen.upright) / 2.0;
    let line = |from, to| (screen.shown_at(from), screen.shown_at(to));
    out.push(line((x - arm, y), (x + arm, y)));
    out.push(line((x, y - arm), (x, y + arm)));
}

/// A line on screen, from the first point to the second.
type Line = (PointD, PointD);

/// Whether dots that reach `margin` past the line from `from` to `to` can show inside `area`: most rings of a zoomed
/// photo lie outside it, and each would cost its dots at every frame.
pub fn line_reaches(area: RectD, from: PointD, to: PointD, margin: f64) -> bool {
    from.x.max(to.x) >= area.x - margin
        && from.x.min(to.x) <= area.right() + margin
        && from.y.max(to.y) >= area.y - margin
        && from.y.min(to.y) <= area.bottom() + margin
}

/// The rings and the handles of the spot tool; `rings` false hides the rings of the placed spots.
fn spot_marks(vm: &MainViewModel, rings: bool, screen: &Screen) -> (Vec<Line>, Vec<(MaskHandle, PointD)>) {
    let selected = vm.selected_spot();
    let mut lines = Vec::new();
    let mut handles = Vec::new();
    let proposals = vm.blemish_proposals();
    for proposal in proposals {
        if proposal.chosen {
            spot_ring(&mut lines, proposal.center, proposal.radius, screen);
        } else {
            spot_cross(&mut lines, proposal.center, proposal.radius, screen);
        }
    }
    if rings && proposals.is_empty() {
        for spot in vm.spots() {
            spot_ring(&mut lines, spot.target, spot.radius, screen);
        }
        if let Some((_, spot)) = selected {
            spot_ring(&mut lines, spot.source, spot.radius, screen);
        }
    }
    // A spot that waits for its source shows where it was asked for.
    for (target, radius) in vm.pending_spots() {
        spot_ring(&mut lines, target, radius, screen);
    }
    if let Some((_, spot)) = selected {
        let on_screen = |point| screen.shown_at(place(point, screen.upright));
        handles.push((MaskHandle::SpotSource, on_screen(spot.source)));
        handles.push((MaskHandle::SpotTarget, on_screen(spot.target)));
    }
    (lines, handles)
}

/// `shape` after `drag` on the photo of size `upright` shown with `look`. A handle moves from where `shape` has it.
pub fn dragged_shape(shape: &Shape, drag: MaskDrag, look: &EditLook, upright: (i32, i32)) -> Shape {
    match drag {
        MaskDrag::Handle(handle, by) => {
            let screen = Screen::new(look, upright);
            let Some(shown) = screen.handle(shape, handle) else {
                return shape.clone();
            };
            let at = PointD {
                x: shown.x + by.x,
                y: shown.y + by.y,
            };
            moved_handle(shape, handle, screen.source_at(at), upright)
        }
        MaskDrag::Place { from, to } => {
            let screen = Screen::new(look, upright);
            placed(shape, screen.source_at(from), screen.source_at(to), upright)
        }
    }
}

/// The red picture: Pbgra32, alpha half the weight of the mask. Two are equal when they are the same buffer.
#[derive(Debug, Clone)]
pub struct Picture(pub Arc<PixelBuffer>);

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.0.id() == other.0.id()
    }
}

/// The picture of the look, size and mask it was made for, and the raster of a painted brush with the size of its
/// source: a growing stroke is drawn on it instead of all of them anew.
#[derive(Debug, Default)]
pub struct PictureCache {
    picture: RefCell<Option<(PictureKey, Picture)>>,
    brush: RefCell<Option<((i32, i32), BrushRaster)>>,
    layers: RefCell<Layers>,
    ranges_weighed: Cell<u64>,
}

#[derive(Debug, PartialEq)]
struct PictureKey {
    look: EditLook,
    upright: (i32, i32),
    shape: Shape,
    invert: bool,
    range: Option<Range>,
    /// [`HeldRangeMap::id`]; 0 without a range.
    map: u64,
}

/// The geometry of a look and the size of the upright photo: what places the pixels of a picture.
type Placement = (EditLook, (i32, i32));
/// One value for every pixel of a picture, row by row, and what they were made of.
type Layer<K, V> = Option<(K, Vec<V>)>;

/// What the picture of a mask with a range is put together from.
#[derive(Debug, Default)]
struct Layers {
    /// The weight of the shape, by the shape and its inversion.
    shape: Layer<(Placement, Shape, bool), f32>,
    /// The colour of the map under the pixel, blue first, by the map.
    colors: Layer<(Placement, u64), [u8; 3]>,
    /// The weight of the range, by the map and the range.
    factors: Layer<(Placement, u64, Range), f32>,
}

/// The values of `layer`, made anew when `key` is another one.
fn layer_of<K: PartialEq, V>(layer: &mut Layer<K, V>, key: K, make: impl FnOnce() -> Option<Vec<V>>) -> Option<&[V]> {
    if layer.as_ref().is_none_or(|(held, _)| *held != key) {
        *layer = Some((key, make()?));
    }
    layer.as_ref().map(|(_, values)| values.as_slice())
}

impl PictureCache {
    /// Frees the picture.
    pub(crate) fn clear(&self) {
        self.picture.borrow_mut().take();
        self.brush.borrow_mut().take();
        *self.layers.borrow_mut() = Layers::default();
    }

    /// How often the colours under a picture were weighed by a range.
    pub(crate) fn ranges_weighed(&self) -> u64 {
        self.ranges_weighed.get()
    }

    /// The picture of `mask`; `None` when it cannot be made, and for a mask with a range without its `map`.
    pub(crate) fn get(
        &self,
        look: &EditLook,
        upright: (i32, i32),
        mask: &Mask,
        map: Option<&HeldRangeMap>,
    ) -> Option<Picture> {
        let ranged = match &mask.range {
            Some(range) => Some((range, map?)),
            None => None,
        };
        // Only the geometry of the look places the picture: a slider of a value keeps it.
        let key = PictureKey {
            look: EditLook {
                geometry: look.geometry,
                crop: look.crop,
                lens: look.lens,
                raw: RawRecipe {
                    source: look.raw.source,
                    profile: look.raw.profile,
                    ..RawRecipe::default()
                },
                profile: look.profile.clone(),
                database: look.database,
                ..EditLook::default()
            },
            upright,
            shape: mask.shape.clone(),
            invert: mask.invert,
            range: mask.range.clone(),
            map: ranged.map_or(0, |(_, held)| held.id),
        };
        if let Some((old, picture)) = self.picture.borrow().as_ref()
            && *old == key
        {
            return Some(picture.clone());
        }
        let buffer = match ranged {
            Some((range, held)) => self.ranged_picture(&key, range, &held.map)?,
            None => red_picture(&key, &mut self.brush.borrow_mut())?,
        };
        let picture = Picture(Arc::new(buffer));
        *self.picture.borrow_mut() = Some((key, picture.clone()));
        Some(picture)
    }

    /// [`red_picture`] of a mask with a range: the shape weight times the range weight of the colour under each pixel.
    fn ranged_picture(&self, key: &PictureKey, range: &Range, map: &RangeMap) -> Option<PixelBuffer> {
        let (look, upright) = (&key.look, key.upright);
        let size = picture_size(look, upright)?;
        let placement = (look.clone(), upright);
        let mut layers = self.layers.borrow_mut();
        let Layers { shape, colors, factors } = &mut *layers;
        let shape = layer_of(shape, (placement.clone(), key.shape.clone(), key.invert), || {
            let mut brush = self.brush.borrow_mut();
            let weight = weighed(key, &mut brush)?;
            let mut out = Vec::new();
            // In `0..=1`.
            for_each_position(look, upright, size, |x, y| out.push(weight.at(x, y) as f32));
            Some(out)
        })?;
        let colors = layer_of(colors, (placement.clone(), key.map), || {
            let mut out = Vec::new();
            for_each_position(look, upright, size, |x, y| {
                let [red, green, blue] = map.range_color_at(x, y, upright);
                out.push([blue, green, red]);
            });
            Some(out)
        })?;
        let factors = layer_of(factors, (placement, key.map, range.clone()), || {
            self.ranges_weighed.set(self.ranges_weighed.get().saturating_add(1));
            // In `0..=1`.
            Some(colors.iter().map(|&bgr| range_factor(range, bgr) as f32).collect())
        })?;
        let alphas = shape
            .iter()
            .zip(factors)
            .map(|(&shape, &factor)| alpha_of(f64::from(shape) * f64::from(factor)));
        painted(size, alphas)
    }
}

/// What the renderer multiplies the shape weight of a mask with `range` by, for the colour `bgr` of its map.
fn range_factor(range: &Range, bgr: [u8; 3]) -> f64 {
    match &range.kind {
        // Nothing sampled selects nothing, inverted or not.
        RangeKind::Color { colors, .. } if colors.is_empty() => 0.0,
        kind if range.invert => 1.0 - range_weight(kind, bgr),
        kind => range_weight(kind, bgr),
    }
}

/// Where the mask of a picture acts.
enum Weighed<'a> {
    Shape(MaskWeight),
    Painted { raster: &'a BrushRaster, invert: bool },
}

impl Weighed<'_> {
    fn at(&self, x: f64, y: f64) -> f64 {
        match self {
            Self::Shape(weight) => weight.at(x, y),
            Self::Painted { raster, invert: false } => raster.sample(x, y),
            Self::Painted { raster, invert: true } => 1.0 - raster.sample(x, y),
        }
    }
}

/// The weight of the shape of `key`; a brush is drawn on the raster kept in `brush`.
fn weighed<'a>(key: &PictureKey, brush: &'a mut Option<((i32, i32), BrushRaster)>) -> Option<Weighed<'a>> {
    let upright = key.upright;
    let Shape::Brush { strokes } = &key.shape else {
        let weight = MaskWeight::of(&key.shape, key.invert, upright.0, upright.1).ok()?;
        return Some(Weighed::Shape(weight));
    };
    let mut raster = match brush.take() {
        Some((size, raster)) if size == upright => raster,
        _ => BrushRaster::new(upright.0, upright.1).ok()?,
    };
    raster.update(strokes);
    let (_, raster) = brush.insert((upright, raster));
    Some(Weighed::Painted {
        raster,
        invert: key.invert,
    })
}

/// The size of the picture over a photo of size `upright` shown with `look`.
fn picture_size(look: &EditLook, upright: (i32, i32)) -> Option<(i32, i32)> {
    let (shown_width, shown_height) = look.size(upright.0, upright.1);
    if shown_width <= 0 || shown_height <= 0 {
        return None;
    }
    let scale = (f64::from(PICTURE_SIDE) / f64::from(shown_width.max(shown_height))).min(1.0);
    // Between 1 and `PICTURE_SIDE`.
    let side = |length: i32| (f64::from(length) * scale).round().max(1.0) as i32;
    Some((side(shown_width), side(shown_height)))
}

/// Calls `visit` with the position of the upright photo under every pixel of a picture of `width` x `height`, row by row.
fn for_each_position(
    look: &EditLook,
    upright: (i32, i32),
    (width, height): (i32, i32),
    mut visit: impl FnMut(f64, f64),
) {
    let screen = Screen::new(look, upright);
    let (shown_width, shown_height) = screen.shown;
    let length = |side: i32| usize::try_from(side).unwrap_or(0);
    let (wide, high) = (length(width), length(height));
    let (columns, lines) = (wide.div_ceil(MAP_STEP) + 1, high.div_ceil(MAP_STEP) + 1);
    let node =
        |at: usize, size: i32, shown: i32| ((at * MAP_STEP) as f64 + 0.5) * f64::from(shown) / f64::from(size) - 0.5;
    let mut map = Vec::with_capacity(columns * lines);
    for line in 0..lines {
        for column in 0..columns {
            let x = node(column, width, shown_width);
            let y = node(line, height, shown_height);
            map.push(screen.map.source(x, y));
        }
    }
    let mix = |a: (f64, f64), b: (f64, f64), t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    for line in 0..high {
        let (cell_y, fy) = (line / MAP_STEP, (line % MAP_STEP) as f64 / MAP_STEP as f64);
        for x in 0..wide {
            let (cell_x, fx) = (x / MAP_STEP, (x % MAP_STEP) as f64 / MAP_STEP as f64);
            let first = cell_y * columns + cell_x;
            let top = mix(map[first], map[first + 1], fx);
            let bottom = mix(map[first + columns], map[first + columns + 1], fx);
            let (from_x, from_y) = mix(top, bottom, fy);
            visit(from_x, from_y);
        }
    }
}

/// The alpha of a pixel of the picture: half the weight.
fn alpha_of(weight: f64) -> u8 {
    // At most half of 255.
    (weight * 127.5).round() as u8
}

/// The picture of `width` x `height` with the alphas, row by row.
fn painted((width, height): (i32, i32), mut alphas: impl Iterator<Item = u8>) -> Option<PixelBuffer> {
    let wide = usize::try_from(width).ok()?;
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Pbgra32).ok()?;
    for y in 0..height {
        let row = buffer.get_row_mut(y).ok()?;
        for (pixel, alpha) in row.chunks_exact_mut(4).take(wide).zip(&mut alphas) {
            // Premultiplied red: blue, green, red, alpha.
            pixel.copy_from_slice(&[0, 0, alpha, alpha]);
        }
    }
    Some(buffer)
}

fn red_picture(key: &PictureKey, brush: &mut Option<((i32, i32), BrushRaster)>) -> Option<PixelBuffer> {
    let size = picture_size(&key.look, key.upright)?;
    let weight = weighed(key, brush)?;
    let mut alphas = Vec::new();
    for_each_position(&key.look, key.upright, size, |x, y| {
        alphas.push(alpha_of(weight.at(x, y)))
    });
    painted(size, alphas.into_iter())
}

/// The lines of `shape` as pieces between fractions of the shown photo: a gradient's axis and its two ends, or the ring
/// of a radial mask and the arm of its turning handle.
fn lines_of(shape: &Shape, screen: &Screen) -> Vec<(PointD, PointD)> {
    let upright = screen.upright;
    let mut out = Vec::new();
    let mut path = |pieces: u32, at: &dyn Fn(f64) -> (f64, f64)| {
        let point = |piece: u32| screen.shown_at(at(f64::from(piece) / f64::from(pieces)));
        out.extend((0..pieces).map(|piece| (point(piece), point(piece + 1))));
    };
    let between = |a: (f64, f64), b: (f64, f64), t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    if let Shape::Linear { from, to } = *shape {
        let (from, to) = (place(from, upright), place(to, upright));
        path(LINE_PIECES, &|t| between(from, to, t));
        let length = (to.0 - from.0).hypot(to.1 - from.1);
        if length > 0.0 {
            let reach = long_side(upright) / length;
            let across = (-(to.1 - from.1) * reach, (to.0 - from.0) * reach);
            for end in [from, to] {
                let start = (end.0 - across.0, end.1 - across.1);
                let stop = (end.0 + across.0, end.1 + across.1);
                path(2 * LINE_PIECES, &|t| between(start, stop, t));
            }
        }
    } else if let Some(ellipse) = Ellipse::of(shape, upright) {
        path(RING_PIECES, &|t| {
            let (sin, cos) = (t * std::f64::consts::TAU).sin_cos();
            ellipse.at(ellipse.radii.0 * cos, ellipse.radii.1 * sin)
        });
        if let Some((along, _)) = screen.turn(shape) {
            // From the end of the ring on the handle's side.
            let (ring, turn) = (ellipse.at(0.0, ellipse.radii.1.copysign(along)), ellipse.at(0.0, along));
            path(1, &|t| between(ring, turn, t));
        }
    }
    out
}

/// The selected mask as it is shown. Lines and handles are fractions of the photo.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub target: Target,
    /// What the item of the photo is for: `target`, but in the spot tool it outlives a spot that arrives.
    pub area: Target,
    /// The photo in viewport coordinates: origin and size on screen.
    pub photo: RectD,
    /// `None` while the overlay is off.
    pub picture: Option<Picture>,
    pub lines: Vec<(PointD, PointD)>,
    pub handles: Vec<(MaskHandle, PointD)>,
    /// The spot tool: a click on the photo places a spot.
    pub spots: bool,
    /// The photo takes the wheel and shows a ring under the pointer: the radius of the brush, or of the next spot, as a
    /// fraction of the photo's width on screen.
    pub brush: Option<f64>,
    /// Colours are picked for the mask of this index: a click on the photo takes one.
    pub pick: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without the tool or a mask, and until a picture of the right size is on screen.
    pub frame: Option<Frame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

impl Action {
    /// Takes in `next`, a later move of the same frame: the positions of a painting press are all kept, of anything
    /// else the newer one counts.
    pub fn absorb(&mut self, next: Self) {
        if self.target == next.target
            && let (Command::Paint { to, .. }, Command::Paint { to: more, .. }) = (&mut self.command, &next.command)
        {
            to.extend_from_slice(more);
        } else {
            *self = next;
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Drag(MaskDrag),
    DragEnd,
    /// A click on the photo in the spot tool, at this fraction of it.
    Spot(PointD),
    /// The wheel over the photo in the spot tool, in spot sizes; `on_spot`: over a handle of the selected spot.
    SpotSize {
        steps: i32,
        on_spot: bool,
    },
    /// The target, or the source, of the selected spot is this far from where it was pressed.
    MoveSpot {
        source: bool,
        by: PointD,
    },
    /// The brush was pressed at this fraction of the photo and moved to each of `to`.
    Paint {
        from: PointD,
        to: Vec<PointD>,
    },
    /// A click with the brush.
    Dab(PointD),
    /// The wheel over the painted photo, in brush sizes.
    Resize(i32),
    /// A click that picks a colour for the range of the mask `index`, at this fraction of the photo.
    Pick {
        index: usize,
        at: PointD,
    },
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
    let photo = shell.photo;
    let positive = |value: f64| value.is_finite() && value > 0.0;
    let frame = || {
        if !positive(photo.width) || !positive(photo.height) {
            return None;
        }
        let (look, upright) = vm.mask_frame()?;
        let tool = vm.mask_tool()?;
        let target = Target {
            photo: vm.edit_photo()?.to_owned(),
            folder_epoch: vm.workspace_revisions().folder,
            gesture: vm.edit_gesture()?,
        };
        let screen = Screen::new(&look, upright);
        // The radius of the brush or of a spot as a fraction of the photo's width on screen.
        let brush_on_screen = |radius: i32| {
            let pixels = f64::from(radius) * long_side(upright) / f64::from(LOCALS_SCALE);
            pixels / f64::from(screen.shown.0.max(1))
        };
        if tool.spots {
            let (lines, handles) = spot_marks(vm, tool.overlay, &screen);
            let area = Target {
                gesture: vm.spot_area_gesture()?,
                ..target.clone()
            };
            return Some(Frame {
                target,
                area,
                photo,
                picture: None,
                lines,
                handles,
                spots: true,
                brush: Some(brush_on_screen(vm.spot_settings().radius)),
                pick: None,
            });
        }
        if tool.removing {
            // The Remove tool: what is painted and not removed yet.
            let picture = tool
                .overlay
                .then(|| vm.mask_picture(&look, upright, &vm.painted_mask()))
                .flatten();
            return Some(Frame {
                area: target.clone(),
                target,
                photo,
                picture,
                lines: Vec::new(),
                handles: Vec::new(),
                spots: false,
                brush: vm.brush().map(|brush| brush_on_screen(brush.radius)),
                pick: None,
            });
        }
        let (index, mask) = vm.selected_mask()?;
        let pick = tool.picking.then_some(index);
        let shown_handles: &[MaskHandle] = if pick.is_some() {
            &[]
        } else {
            MaskHandle::of(&mask.shape)
        };
        let handles = shown_handles
            .iter()
            .filter_map(|&handle| Some((handle, screen.handle(&mask.shape, handle)?)))
            .collect();
        let picture = vm
            .mask_shown_in_red()
            .then(|| vm.mask_picture(&look, upright, &mask))
            .flatten();
        let brush = vm
            .brush()
            .filter(|_| pick.is_none())
            .map(|brush| brush_on_screen(brush.radius));
        Some(Frame {
            area: target.clone(),
            target,
            photo,
            picture,
            lines: lines_of(&mask.shape, &screen),
            handles,
            spots: false,
            brush,
            pick,
        })
    };
    Snapshot { frame: frame() }
}

/// The photo in the coordinates of `area` (the image area).
pub fn photo_rect(area: RectD, frame: &Frame) -> RectD {
    RectD {
        x: area.x + frame.photo.x,
        y: area.y + frame.photo.y,
        ..frame.photo
    }
}

/// The position of the fraction `at` of `photo`.
pub fn point_on(photo: RectD, at: PointD) -> PointD {
    PointD {
        x: photo.x + at.x * photo.width,
        y: photo.y + at.y * photo.height,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(frame) = &snapshot.frame else {
        return;
    };
    let photo = photo_rect(out.area(), frame);
    let kind = if frame.brush.is_some() {
        ItemKind::PaintArea
    } else {
        ItemKind::DragArea
    };
    out.push(frame.area.index(AREA_CODE), photo, kind, true);
    for &(handle, at) in &frame.handles {
        let centre = point_on(photo, at);
        out.push(
            frame.target.index(handle.code()),
            RectD {
                x: centre.x - GRIP,
                y: centre.y - GRIP,
                width: 2.0 * GRIP,
                height: 2.0 * GRIP,
            },
            // A new spot is selected under the pointer: the wheel and the ring of the next one stay there.
            if frame.spots {
                ItemKind::PaintArea
            } else {
                ItemKind::DragArea
            },
            true,
        );
    }
}

/// The fraction of the photo at `position`; `photo` is the item of the photo.
fn share_of(photo: RectD, position: PointD) -> PointD {
    PointD {
        x: (position.x - photo.x) / photo.width,
        y: (position.y - photo.y) / photo.height,
    }
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let frame = snapshot.frame.as_ref()?;
    // The code of an item and what its command is for.
    let of = |index: u32| match frame.area.code(index) {
        Some(AREA_CODE) => Some((AREA_CODE, &frame.area)),
        _ => frame.target.code(index).map(|code| (code, &frame.target)),
    };
    let (command, target) = match *outcome {
        Outcome::Click { id, at, .. } if frame.pick.is_some() => {
            let (_, target) = of(id.index)?;
            let at = share_of(item?, at);
            (Command::Pick { index: frame.pick?, at }, target)
        }
        Outcome::Click { id, at, .. } if frame.spots => {
            let (code, target) = of(id.index)?;
            let item = item?;
            let command = if code == AREA_CODE {
                Command::Spot(share_of(item, at))
            } else {
                // A handle lies over the photo and may hide a speck: the click is one on the photo there.
                let &(_, centre) = frame.handles.iter().find(|(handle, _)| handle.code() == code)?;
                Command::Spot(PointD {
                    x: centre.x + (at.x - item.x - item.width / 2.0) / frame.photo.width,
                    y: centre.y + (at.y - item.y - item.height / 2.0) / frame.photo.height,
                })
            };
            (command, target)
        }
        Outcome::BrushSize { id, steps } if frame.spots => {
            let (code, target) = of(id.index)?;
            let on_spot = code != AREA_CODE;
            (Command::SpotSize { steps, on_spot }, target)
        }
        Outcome::Click { id, at, .. } if frame.brush.is_some() => {
            let (_, target) = of(id.index)?;
            (Command::Dab(share_of(item?, at)), target)
        }
        Outcome::BrushSize { id, steps } if frame.brush.is_some() => {
            let (_, target) = of(id.index)?;
            (Command::Resize(steps), target)
        }
        Outcome::Drag { id, from, at } => {
            let (code, target) = of(id.index)?;
            let command = if code == AREA_CODE {
                // A spot is placed and a colour picked by a click only.
                if frame.spots || frame.pick.is_some() {
                    return None;
                }
                // The item of the photo is the photo on screen.
                let photo = item?;
                let share = |position: PointD| share_of(photo, position);
                if frame.brush.is_some() {
                    Command::Paint {
                        from: share(from),
                        to: vec![share(at)],
                    }
                } else {
                    Command::Drag(MaskDrag::Place {
                        from: share(from),
                        to: share(at),
                    })
                }
            } else {
                let handle = MaskHandle::ALL.into_iter().find(|handle| handle.code() == code)?;
                let by = PointD {
                    x: (at.x - from.x) / frame.photo.width,
                    y: (at.y - from.y) / frame.photo.height,
                };
                match handle {
                    MaskHandle::SpotSource => Command::MoveSpot { source: true, by },
                    MaskHandle::SpotTarget => Command::MoveSpot { source: false, by },
                    _ => Command::Drag(MaskDrag::Handle(handle, by)),
                }
            };
            (command, target)
        }
        // The last move came before it.
        Outcome::DragEnd { id, .. } | Outcome::DragCancel(id) => {
            let (_, target) = of(id.index)?;
            (Command::DragEnd, target)
        }
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    // The scene on screen may be older than a photo change or a cancelled drag.
    let gesture = Some(action.target.gesture);
    // A click or the wheel is on the photo also after a spot arrived.
    let on_area =
        matches!(action.command, Command::Spot(_) | Command::SpotSize { .. }) && vm.spot_area_gesture() == gesture;
    if vm.edit_gesture() != gesture && !on_area {
        return ChangeSet::default();
    }
    let (photo, epoch) = (&action.target.photo, action.target.folder_epoch);
    match &action.command {
        Command::Drag(drag) => vm.drag_mask(photo, epoch, *drag),
        Command::DragEnd => vm.mask_drag_end(),
        Command::Spot(at) => vm.place_spot(photo, epoch, *at),
        Command::SpotSize { steps, on_spot } => vm.wheel_spot(*steps, *on_spot),
        Command::MoveSpot { source, by } => vm.drag_spot(photo, epoch, *source, *by),
        Command::Paint { from, to } => vm.paint_brush(photo, epoch, *from, to),
        Command::Dab(at) => vm.dab_brush(photo, epoch, *at),
        Command::Resize(steps) => vm.resize_brush(*steps),
        Command::Pick { index, at } => vm.pick_range_color(photo, epoch, *index, *at),
    }
}
