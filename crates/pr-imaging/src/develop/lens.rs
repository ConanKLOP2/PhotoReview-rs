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
//! A purple fringe is what red and blue have above green next to a hard edge; [`Defringe`] takes it away from both.

use pr_core::edit::recipe::LensRecipe;
use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::analysis::pixel_luma;
use super::render::{for_each_band, premultiply, unpremultiply};
use super::wide::{LocalStage, WIDE_MAX, WIDE_WHITE};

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

/// The long side of a photo per pixel of the fringe window's radius.
const FRINGE_SHARE: f64 = 1500.0;

/// The luma difference in the window where the greying starts, and where it is complete.
const FRINGE_FROM: f32 = 40.0;
const FRINGE_FULL: f32 = 100.0;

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
    /// `None` when the corner light of `lens` changes nothing on a `width` x `height` photo.
    pub(super) fn of(lens: &LensRecipe, width: i32, height: i32) -> Option<Self> {
        let lens = lens.clamped();
        if lens.falloff == 0 || width <= 0 || height <= 0 {
            return None;
        }
        let (width, height) = (f64::from(width), f64::from(height));
        let stops = FALLOFF_STOPS * f64::from(lens.falloff) / 100.0;
        // Half of `1 + M / 25`, as the table is over the squared distance.
        let exponent = (3.0 + f64::from(lens.falloff_mid) / 25.0) / 2.0;
        let gains = (0..=STEPS)
            .map(|step| {
                let gain = (stops * (step as f64 / STEPS as f64).powf(exponent)).exp2();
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
        // The cast is of `0..=WIDE_MAX`.
        lifted.round().clamp(0.0, f32::from(WIDE_MAX)) as u16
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
}

impl Warp {
    /// `None` when `lens` moves no pixel of a `width` x `height` photo.
    pub(super) fn of(lens: &LensRecipe, width: i32, height: i32) -> Option<Self> {
        let lens = lens.clamped();
        if !lens.warps() || width <= 0 || height <= 0 {
            return None;
        }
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
        Some(Self {
            centre: ((width - 1.0) / 2.0, (height - 1.0) / 2.0),
            fill,
            bend: k * fill * fill / diagonal,
            edges: (lens.ca_red != 0 || lens.ca_blue != 0).then_some((1.0 + red, 1.0 + blue)),
        })
    }

    /// Where green, and with it the picture, of the corrected position `(x, y)` lies in the captured photo.
    pub(super) fn green(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.centre.0, y - self.centre.1);
        let factor = self.fill * (1.0 + self.bend * (dx * dx + dy * dy));
        (self.centre.0 + dx * factor, self.centre.1 + dy * factor)
    }

    /// Where red and blue lie for the green position `(x, y)` of the captured photo.
    pub(super) fn edges(&self, (x, y): (f64, f64)) -> Option<[(f64, f64); 2]> {
        let (red, blue) = self.edges?;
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
        // With a negative bend the map turns back beyond this radius; nothing of the photo lies there.
        let turn = if self.bend < 0.0 {
            (-1.0 / (3.0 * self.bend)).sqrt()
        } else {
            f64::INFINITY
        };
        let mut radius = (distance / self.fill).min(turn / 2.0);
        for _ in 0..NEWTON_STEPS {
            let square = self.bend * radius * radius;
            let slope = self.fill * (1.0 + 3.0 * square);
            if slope < 1e-9 {
                break;
            }
            radius = (radius - (self.fill * radius * (1.0 + square) - distance) / slope).min(turn);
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
