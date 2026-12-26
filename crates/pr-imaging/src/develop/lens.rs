//! Manual lens correction (Rust-only): the light of the corners, distortion, colour edges and purple fringes. Every
//! distance is from the centre of the whole upright photo, as a share of half its diagonal, so a reduced copy of the
//! photo is corrected the same way.
//!
//! Corner light multiplies the linear light by `2^(1.5 A / 100 * r^(1 + M / 25))`, `M = 50 + midpoint`. It works in the
//! wide range, so that a later darkening still finds what it lifted over white.
//!
//! Distortion and colour edges are one inverse map, [`Warp`], from the corrected picture to the captured one: a pixel
//! `p` (from the centre) is sampled at `s p (1 + k (s r)^2)` with `k = -0.15 D / 100`, red and blue another
//! `1 + 0.002 v / 100` times as far out as green. `s` keeps the frame filled at the same size.
//!
//! The lens profile inside a file ([`LensProfile`]) is part of the same two maps and comes before the manual values: the
//! manual [`Warp`] works on the picture the profile corrected, and the profile's corner light is in the same table as the
//! manual one. It is centred on the middle of the picture, so it does not depend on how the camera was held.
//!
//! A profile of the lens database ([`DatabaseProfile`]) takes the same place in both: the photo is bent by it under the
//! manual values, red and blue are moved from green after that bend, and its corner light is in the table too. A look
//! has at most one of the two profiles ([`Look`](super::Look)).
//!
//! A purple fringe is what red and blue have above green next to a hard edge; [`Defringe`] takes it away from both.

use std::sync::Arc;

use pr_core::edit::recipe::LensRecipe;
use pr_core::lens::LensProfile as Measured;
use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::analysis::pixel_luma;
use super::render::{for_each_band, premultiply, unpremultiply};
use super::wide::{LocalStage, WIDE_WHITE, to_wide};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Stops of the corner at corner light 100.
const FALLOFF_STOPS: f64 = 1.5;

/// Steps of the table over the squared distance.
const STEPS: usize = 4096;

/// The largest wide value of the straight segment of sRGB, 0.04045 of white.
const TOE: u16 = 660;

/// The `k` of distortion 100.
const BEND: f64 = 0.15;

/// The share of the distance that a colour edge value of 100 moves red or blue.
const EDGE_SHARE: f64 = 0.002;

/// Halvings and Newton steps: both end far below a thousandth of a pixel.
const BISECTIONS: u32 = 60;
const NEWTON_STEPS: u32 = 32;

/// Places of the border at which the zoom of a profile is checked.
const BORDER_SAMPLES: u32 = 64;

/// The long side of a photo per pixel of the fringe window's radius.
const FRINGE_SHARE: f64 = 1500.0;

/// The luma difference in the window where the greying starts, and where it is complete.
const FRINGE_FROM: f32 = 40.0;
const FRINGE_FULL: f32 = 100.0;

/// How far beyond the corners the polynomials of a profile are followed, in half diagonals; further out they stay as
/// they are there. A reader of profiles refuses one that turns back before this.
pub const PROFILE_REACH: f64 = 1.25;

/// The radial corrections a file says its lens needs. Every radius is a share of half the diagonal of the sensor picture,
/// from its middle. All values are finite, and the reader that makes one has checked that they are plausible.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LensProfile {
    /// Red, green and blue: the captured radius of the corrected radius `r` is `r (k0 + k1 r^2 + k2 r^4 + k3 r^6)`.
    pub warp: Option<[[f64; 4]; 3]>,
    /// The linear light is multiplied by `1 + k0 r^2 + k1 r^4 + k2 r^6 + k3 r^8 + k4 r^10`.
    pub vignette: Option<[f64; 5]>,
    /// The file lists the corner light after the warp, so its radius is that of the corrected picture.
    pub vignette_after_warp: bool,
}

impl Eq for LensProfile {}

impl LensProfile {
    /// The gain of the linear light at the radius `captured` of the captured picture.
    fn gain(&self, captured: f64) -> f64 {
        let Some([k0, k1, k2, k3, k4]) = self.vignette else {
            return 1.0;
        };
        let radius = match &self.warp {
            Some([_, green, _]) if self.vignette_after_warp => corrected_radius(green, captured),
            _ => captured,
        };
        let square = radius.min(1.0) * radius.min(1.0);
        1.0 + square * (k0 + square * (k1 + square * (k2 + square * (k3 + square * k4))))
    }
}

/// `k0 + k1 r^2 + k2 r^4 + k3 r^6` at `square = r^2`.
fn radial_factor(plane: &[f64; 4], square: f64) -> f64 {
    let square = square.min(PROFILE_REACH * PROFILE_REACH);
    plane[0] + square * (plane[1] + square * (plane[2] + square * plane[3]))
}

/// The radius `r` with `r * radial_factor(plane, r^2) = captured`, for a plane that does not turn back.
fn corrected_radius(plane: &[f64; 4], captured: f64) -> f64 {
    let (mut low, mut high) = (0.0_f64, 2.0 * captured);
    for _ in 0..BISECTIONS {
        let middle = (low + high) / 2.0;
        if middle * radial_factor(plane, middle * middle) < captured {
            low = middle;
        } else {
            high = middle;
        }
    }
    (low + high) / 2.0
}

/// What the lens database says about one photo, as a [`Look`](super::Look) carries it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DatabaseProfile(pub pr_core::lens::LensProfile);

/// Its numbers come from the parser of the database and its interpolations, which give finite values only.
impl Eq for DatabaseProfile {}

/// The radius the database profile counts in, a share of half the diagonal, of the squared distance `square` in pixels
/// from the middle; `inverse` is one over the squared half diagonal.
fn database_radius(square: f64, inverse: f64) -> f64 {
    (square * inverse).sqrt()
}

/// Why the profile of a file is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileRefusal {
    /// The file could not be read.
    Unreadable,
    /// The data is cut off or does not have the length it says.
    Damaged,
    /// More than a megabyte of it.
    TooLarge,
    /// It asks for a correction that is not done here.
    Unsupported,
    /// It corrects a tilted lens (tangential terms).
    Tangential,
    /// Its centre is not the middle of the picture.
    OffCentre,
    /// It was made for another picture size than the decoded one.
    Size,
    /// A number in it cannot be right.
    Values,
}

/// What a file says about the lens profile of its picture.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProfileState {
    /// It carries none.
    #[default]
    None,
    Usable(Arc<LensProfile>),
    Refused(ProfileRefusal),
}

impl ProfileState {
    /// The profile that can be applied.
    pub fn usable(&self) -> Option<&Arc<LensProfile>> {
        match self {
            Self::Usable(profile) => Some(profile),
            Self::None | Self::Refused(_) => None,
        }
    }
}

/// The corner light of one photo size.
#[derive(Debug)]
pub(super) struct Falloff {
    centre: (f64, f64),
    /// One over the squared half diagonal.
    inverse: f64,
    /// The linear gain and its `1 / 2.4` power at `STEPS + 1` even steps of the squared distance.
    gains: Vec<(f32, f32)>,
    /// `linear^(1 / 2.4)` of the wide values up to [`TOE`].
    roots: Vec<f32>,
    /// The wide value of the straight segment for a result of the power segment that lies in it, by that result.
    feet: Vec<f32>,
}

impl Falloff {
    /// `None` when the corner light of `lens`, `profile` and `database` changes nothing on a `width` x `height` photo.
    pub(super) fn of(
        lens: &LensRecipe,
        profile: Option<&LensProfile>,
        database: Option<&Measured>,
        width: i32,
        height: i32,
    ) -> Option<Self> {
        let lens = lens.clamped();
        let profile = profile.filter(|profile| profile.vignette.is_some());
        let database = database.filter(|database| database.has_vignetting());
        if (lens.falloff == 0 && profile.is_none() && database.is_none()) || width <= 0 || height <= 0 {
            return None;
        }
        let (width, height) = (f64::from(width), f64::from(height));
        let stops = FALLOFF_STOPS * f64::from(lens.falloff) / 100.0;
        // Half of `1 + M / 25`, as the table is over the squared distance.
        let exponent = (3.0 + f64::from(lens.falloff_mid) / 25.0) / 2.0;
        let gains = (0..=STEPS)
            .map(|step| {
                let square = step as f64 / STEPS as f64;
                let manual = (stops * square.powf(exponent)).exp2();
                let radius = square.sqrt();
                let gain = profile.map_or(1.0, |profile| profile.gain(radius))
                    * database.map_or(1.0, |database| database.gain(radius))
                    * manual;
                (gain as f32, gain.powf(1.0 / 2.4) as f32)
            })
            .collect();
        let white = f64::from(WIDE_WHITE);
        let roots = (0..=TOE)
            .map(|value| (f64::from(value) / white / 12.92).powf(1.0 / 2.4) as f32)
            .collect();
        let feet = (0..=TOE)
            .map(|value| (12.92 * ((f64::from(value) / white + 0.055) / 1.055).powf(2.4) * white) as f32)
            .collect();
        Some(Self {
            centre: ((width - 1.0) / 2.0, (height - 1.0) / 2.0),
            inverse: 4.0 / (width * width + height * height),
            gains,
            roots,
            feet,
        })
    }

    /// The gain and its root at the pixel `(x, y)`.
    fn gain_at(&self, x: f64, y: f64) -> (f32, f32) {
        let (dx, dy) = (x - self.centre.0, y - self.centre.1);
        let place = ((dx * dx + dy * dy) * self.inverse).clamp(0.0, 1.0) * STEPS as f64;
        let step = (place as usize).min(STEPS - 1);
        let rest = (place - step as f64) as f32;
        let (low, high) = (self.gains[step], self.gains[step + 1]);
        (low.0 + (high.0 - low.0) * rest, low.1 + (high.1 - low.1) * rest)
    }

    /// The wide value `value` with its linear light multiplied: `gain`, whose `1 / 2.4` power is `root`.
    fn lifted(&self, value: u16, gain: f32, root: f32) -> u16 {
        let offset = 0.055 * f32::from(WIDE_WHITE);
        let toe = f32::from(TOE);
        let lifted = if value <= TOE {
            let straight = f32::from(value) * gain;
            if straight <= toe {
                straight
            } else {
                (1.0 + 0.055) * f32::from(WIDE_WHITE) * root * self.roots[usize::from(value)] - offset
            }
        } else {
            // The power segment of sRGB stays a straight line under a gain.
            let raised = (f32::from(value) + offset) * root - offset;
            if raised > toe {
                raised
            } else {
                self.feet[(raised.round().max(0.0) as usize).min(usize::from(TOE))]
            }
        };
        to_wide(lifted)
    }
}

impl LocalStage for Falloff {
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3] {
        let (gain, root) = self.gain_at(x, y);
        bgr.map(|value| self.lifted(value, gain, root))
    }
}

/// The inverse map of distortion and colour edges, from the corrected photo to the captured one, both of one size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Warp {
    centre: (f64, f64),
    /// The zoom that keeps the frame filled.
    fill: f64,
    /// `k fill^2` over the squared half diagonal.
    bend: f64,
    /// How far out red and blue lie, as a share of green; `None` without colour edges.
    edges: Option<(f64, f64)>,
    /// The distortion profile, applied to what the manual values give.
    profile: Option<Radial>,
    /// The database profile, in the same place; never with `profile`.
    database: Option<Bend>,
}

/// The distortion and colour edges of a [`DatabaseProfile`] on one photo size.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bend {
    profile: Measured,
    /// One over the squared half diagonal.
    inverse: f64,
    /// The zoom that keeps the frame filled.
    zoom: f64,
    /// Beyond this radius the distortion stays as it is there, so that the map never turns back.
    limit: f64,
}

impl Bend {
    fn of(profile: &Measured, width: i32, height: i32, inverse: f64) -> Self {
        Self {
            profile: *profile,
            inverse,
            zoom: profile.fill(width, height),
            limit: profile.monotone_limit(),
        }
    }

    /// What a position at the squared distance `square` in pixels is multiplied by to give the captured one of green.
    fn factor(&self, square: f64) -> f64 {
        let radius = self.zoom * database_radius(square, self.inverse);
        self.zoom * self.profile.distortion(radius.min(self.limit))
    }

    /// The squared distance that [`Bend::factor`] brings to `distance`, both in pixels.
    fn source_distance(&self, distance: f64) -> f64 {
        let half = self.inverse.sqrt().recip();
        let captured = distance / half;
        let at_limit = self.profile.distortion(self.limit);
        let radius = if self.limit * at_limit <= captured {
            captured / at_limit
        } else {
            let (mut low, mut high) = (0.0_f64, self.limit);
            for _ in 0..BISECTIONS {
                let middle = (low + high) / 2.0;
                if middle * self.profile.distortion(middle) < captured {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            (low + high) / 2.0
        };
        radius / self.zoom * half
    }
}

/// The distortion part of a [`LensProfile`] on one photo size.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Radial {
    planes: [[f64; 4]; 3],
    /// One over the squared half diagonal.
    inverse: f64,
}

impl Radial {
    /// The factor of the channel `plane` at the squared distance `square` in pixels.
    fn factor(&self, plane: usize, square: f64) -> f64 {
        radial_factor(&self.planes[plane], square * self.inverse)
    }

    /// Red or blue is bent otherwise than green.
    fn splits(&self) -> bool {
        self.planes[0] != self.planes[1] || self.planes[2] != self.planes[1]
    }
}

impl Warp {
    /// `None` when `lens`, `profile` and `database` move no pixel of a `width` x `height` photo.
    pub(super) fn of(
        lens: &LensRecipe,
        profile: Option<&LensProfile>,
        database: Option<&Measured>,
        width: i32,
        height: i32,
    ) -> Option<Self> {
        let lens = lens.clamped();
        let planes = profile.and_then(|profile| profile.warp);
        let database = database.filter(|database| database.has_distortion() || database.has_colour_edges());
        if (!lens.warps() && planes.is_none() && database.is_none()) || width <= 0 || height <= 0 {
            return None;
        }
        let pixels = (width, height);
        let (width, height) = (f64::from(width), f64::from(height));
        let diagonal = (width * width + height * height) / 4.0;
        let k = -BEND * f64::from(lens.distortion) / 100.0;
        let red = EDGE_SHARE * f64::from(lens.ca_red) / 100.0;
        let blue = EDGE_SHARE * f64::from(lens.ca_blue) / 100.0;
        // The point of the frame that lands on the border first: the middle of a long side when the frame is pushed
        // outwards, a corner when it is pulled in.
        let reach = if k < 0.0 {
            let short = width.min(height) / 2.0;
            short * short / diagonal
        } else {
            1.0
        };
        let outermost = 1.0 + red.max(blue).max(0.0);
        let fill = if k == 0.0 {
            1.0 / outermost
        } else {
            // Rises over the whole of `0..=2` as far as it is below 1: `reach` is at most a half where `k` is negative.
            let (mut low, mut high) = (0.0_f64, 2.0_f64);
            for _ in 0..BISECTIONS {
                let middle = (low + high) / 2.0;
                if middle * (1.0 + k * reach * middle * middle) * outermost < 1.0 {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            (low + high) / 2.0
        };
        let mut warp = Self {
            centre: ((width - 1.0) / 2.0, (height - 1.0) / 2.0),
            fill,
            bend: k * fill * fill / diagonal,
            edges: (lens.ca_red != 0 || lens.ca_blue != 0).then_some((1.0 + red, 1.0 + blue)),
            profile: planes.map(|planes| Radial {
                planes,
                inverse: 1.0 / diagonal,
            }),
            database: database.map(|database| Bend::of(database, pixels.0, pixels.1, 1.0 / diagonal)),
        };
        // The database's own zoom fills the frame; with manual values beside it, the border is checked once more.
        if warp.profile.is_some() || warp.database.is_some() {
            let zoom = warp.profile_zoom(width.min(height) / 2.0, diagonal.sqrt());
            warp.fill *= zoom;
            warp.bend *= zoom * zoom;
        }
        Some(warp)
    }

    /// The largest zoom, at most 1, at which the profile takes no pixel from outside the photo: no channel of a border
    /// pixel lies further out than the pixel itself. The border lies between `near` and `far` from the middle.
    fn profile_zoom(&self, near: f64, far: f64) -> f64 {
        let fits = |zoom: f64| {
            (0..=BORDER_SAMPLES).all(|sample| {
                let radius = near + (far - near) * f64::from(sample) / f64::from(BORDER_SAMPLES);
                let at = (self.centre.0 + radius * zoom, self.centre.1);
                let green = self.green(at.0, at.1);
                let edges = self.edges(at, green).unwrap_or([green; 2]);
                [green, edges[0], edges[1]]
                    .iter()
                    .all(|&(x, _)| x - self.centre.0 <= radius + 1e-6)
            })
        };
        if fits(1.0) {
            return 1.0;
        }
        let (mut low, mut high) = (0.0_f64, 1.0_f64);
        for _ in 0..BISECTIONS {
            let middle = (low + high) / 2.0;
            if fits(middle) {
                low = middle;
            } else {
                high = middle;
            }
        }
        low
    }

    /// Where green, and with it the picture, of the corrected position `(x, y)` lies in the captured photo.
    pub(super) fn green(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.centre.0, y - self.centre.1);
        let mut factor = self.fill * (1.0 + self.bend * (dx * dx + dy * dy));
        if let Some(profile) = &self.profile {
            factor *= profile.factor(1, (dx * dx + dy * dy) * factor * factor);
        }
        if let Some(database) = &self.database {
            factor *= database.factor((dx * dx + dy * dy) * factor * factor);
        }
        (self.centre.0 + dx * factor, self.centre.1 + dy * factor)
    }

    /// Where red and blue lie in the captured photo for the corrected position `corrected`, whose green position is
    /// `(x, y)`.
    pub(super) fn edges(&self, corrected: (f64, f64), (x, y): (f64, f64)) -> Option<[(f64, f64); 2]> {
        let split = self.profile.filter(Radial::splits);
        let measured = self.database.filter(|database| database.profile.has_colour_edges());
        if self.edges.is_none() && split.is_none() && measured.is_none() {
            return None;
        }
        let (mut red, mut blue) = self.edges.unwrap_or((1.0, 1.0));
        if let Some(profile) = split {
            let (dx, dy) = (corrected.0 - self.centre.0, corrected.1 - self.centre.1);
            let factor = self.fill * (1.0 + self.bend * (dx * dx + dy * dy));
            let square = (dx * dx + dy * dy) * factor * factor;
            let green = profile.factor(1, square);
            red *= profile.factor(0, square) / green;
            blue *= profile.factor(2, square) / green;
        }
        if let Some(database) = measured {
            // Red and blue against green where the distortion put it.
            let (dx, dy) = (x - self.centre.0, y - self.centre.1);
            let radius = database_radius(dx * dx + dy * dy, database.inverse);
            red *= database.profile.red(radius);
            blue *= database.profile.blue(radius);
        }
        let at = |share: f64| {
            (
                self.centre.0 + (x - self.centre.0) * share,
                self.centre.1 + (y - self.centre.1) * share,
            )
        };
        Some([at(red), at(blue)])
    }

    /// The inverse of [`Warp::green`], by Newton steps along the radius.
    pub(super) fn corrected(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.centre.0, y - self.centre.1);
        let distance = dx.hypot(dy);
        if distance == 0.0 {
            return (x, y);
        }
        // The distance the manual values alone gave, when a profile bent it further.
        let manual = self.profile.map_or(distance, |profile| {
            let half = profile.inverse.sqrt().recip();
            corrected_radius(&profile.planes[1], distance / half) * half
        });
        let manual = self
            .database
            .map_or(manual, |database| database.source_distance(manual));
        // With a negative bend the map turns back beyond this radius; nothing of the photo lies there.
        let turn = if self.bend < 0.0 {
            (-1.0 / (3.0 * self.bend)).sqrt()
        } else {
            f64::INFINITY
        };
        let mut radius = (manual / self.fill).min(turn / 2.0);
        for _ in 0..NEWTON_STEPS {
            let square = self.bend * radius * radius;
            let slope = self.fill * (1.0 + 3.0 * square);
            if slope < 1e-9 {
                break;
            }
            radius = (radius - (self.fill * radius * (1.0 + square) - manual) / slope).min(turn);
        }
        let share = radius / distance;
        (self.centre.0 + dx * share, self.centre.1 + dy * share)
    }
}

/// Greys purple fringes of a finished picture.
#[derive(Debug, Clone, Copy)]
pub(super) struct Defringe {
    radius: usize,
    /// `0..=1`.
    strength: f32,
}

impl Defringe {
    /// Of a picture made from a `width` x `height` upright buffer; `None` at 0.
    pub(super) fn of(lens: &LensRecipe, width: i32, height: i32) -> Option<Self> {
        let value = lens.clamped().defringe;
        if value == 0 {
            return None;
        }
        // Never negative, and far inside a `usize`.
        let radius = (f64::from(width.max(height).max(0)) / FRINGE_SHARE).round() as usize;
        Some(Self {
            radius: radius.max(1),
            strength: f32::from(value) / 100.0,
        })
    }

    /// Over the whole of `buffer`, in place: the luma range of the window around each pixel is taken from the picture
    /// as it was. After `cancel` the buffer may be incomplete.
    pub(super) fn apply(&self, buffer: &mut PixelBuffer, cancel: &CancelToken) -> Result<(), PixelBufferError> {
        let layout = buffer.layout();
        let width = usize::try_from(buffer.width()).unwrap_or(0);
        let height = usize::try_from(buffer.height()).unwrap_or(0);
        let stride = usize::try_from(buffer.stride()).unwrap_or(0);
        if width == 0 || height == 0 || stride == 0 {
            return Ok(());
        }
        let pixels = i64::from(buffer.width()) * i64::from(buffer.height());
        // The lowest and the highest luma of each pixel's row of the window.
        let length = width.saturating_mul(height).saturating_mul(2);
        let mut rows = Vec::new();
        rows.try_reserve_exact(length)
            .map_err(|_| PixelBufferError::OutOfMemory {
                byte_count: i64::try_from(length).unwrap_or(i64::MAX),
            })?;
        rows.resize(length, 0_u8);
        let source = buffer.bytes()?;
        for_each_band(&mut rows, width * 2, pixels, cancel, |first_row, band| {
            self.row_ranges(layout, &source[first_row * stride..], stride, width, band);
        });
        if cancel.is_canceled() {
            return Ok(());
        }
        for_each_band(buffer.bytes_mut()?, stride, pixels, cancel, |first_row, band| {
            self.grey(layout, &rows, width, first_row, band, stride);
        });
        Ok(())
    }

    /// Fills `band`, whole rows of `2 * width` bytes, from the rows of `source`.
    fn row_ranges(&self, layout: PixelLayout, source: &[u8], stride: usize, width: usize, band: &mut [u8]) {
        let mut luma = vec![0_u8; width];
        for (from, to) in source.chunks(stride).zip(band.chunks_exact_mut(width * 2)) {
            for (value, pixel) in luma.iter_mut().zip(from.chunks_exact(PIXEL)) {
                *value = pixel_luma(layout, pixel);
            }
            for (x, range) in to.chunks_exact_mut(2).enumerate() {
                let window = &luma[x.saturating_sub(self.radius)..(x + self.radius + 1).min(width)];
                let (low, high) = window
                    .iter()
                    .fold((u8::MAX, 0_u8), |(low, high), &value| (low.min(value), high.max(value)));
                range.copy_from_slice(&[low, high]);
            }
        }
    }

    /// Greys the pixels of `band`, whole rows of `stride` bytes of the picture from row `first_row` on.
    fn grey(&self, layout: PixelLayout, rows: &[u8], width: usize, first_row: usize, band: &mut [u8], stride: usize) {
        let line = width * 2;
        let height = rows.len() / line;
        let mut window = vec![0_u8; line];
        for (y, row) in (first_row..).zip(band.chunks_exact_mut(stride)) {
            let above = y.saturating_sub(self.radius);
            let below = (y + self.radius + 1).min(height);
            window.copy_from_slice(&rows[above * line..(above + 1) * line]);
            for other in rows[above * line..below * line].chunks_exact(line).skip(1) {
                for (range, other) in window.chunks_exact_mut(2).zip(other.chunks_exact(2)) {
                    range[0] = range[0].min(other[0]);
                    range[1] = range[1].max(other[1]);
                }
            }
            for (pixel, range) in row.chunks_exact_mut(PIXEL).zip(window.chunks_exact(2)) {
                let edge = f32::from(range[1].saturating_sub(range[0]));
                let t = ((edge - FRINGE_FROM) / (FRINGE_FULL - FRINGE_FROM)).clamp(0.0, 1.0);
                if t > 0.0 {
                    grey_pixel(layout, pixel, t * t * (3.0 - 2.0 * t) * self.strength);
                }
            }
        }
    }
}

/// Takes `share` of the purple of `pixel` away: what both red and blue have above green.
fn grey_pixel(layout: PixelLayout, pixel: &mut [u8], share: f32) {
    let alpha = pixel[3];
    let premultiplied = layout == PixelLayout::Pbgra32 && alpha != 255;
    if premultiplied && alpha == 0 {
        return;
    }
    let straight = |colour: u8| {
        if premultiplied {
            unpremultiply(colour, alpha)
        } else {
            colour
        }
    };
    let (blue, green, red) = (straight(pixel[0]), straight(pixel[1]), straight(pixel[2]));
    let excess = red.saturating_sub(green).min(blue.saturating_sub(green));
    // In `0..=excess`.
    let taken = (f32::from(excess) * share).round() as u8;
    if taken == 0 {
        return;
    }
    let stored = |colour: u8| {
        if premultiplied {
            premultiply(colour, alpha)
        } else {
            colour
        }
    };
    pixel[0] = stored(blue.saturating_sub(taken));
    pixel[2] = stored(red.saturating_sub(taken));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_database_radius_is_one_at_the_corner_of_the_frame() {
        let (width, height) = (80.0_f64, 60.0_f64);
        let inverse = 4.0 / (width * width + height * height);

        let corner = (width / 2.0).powi(2) + (height / 2.0).powi(2);
        assert!((database_radius(corner, inverse) - 1.0).abs() < 1e-12);
        // Half the short side is 30 of the 50 pixels of half the diagonal.
        assert!((database_radius(900.0, inverse) - 0.6).abs() < 1e-12);
        assert_eq!(database_radius(0.0, inverse), 0.0);
    }
}
