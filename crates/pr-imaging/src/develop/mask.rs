//! The masks of one photo (Rust-only: no C# counterpart): where each one acts, what it does to a pixel, and the raster of
//! a brush mask. [`MaskStage`] is the [`LocalStage`] of them.
//!
//! **Where.** Positions are those of the upright source, a whole number being the centre of a pixel, so a stored position
//! `f` (in parts of the width) is the position `f * width - 0.5`. With `S(t) = t^2 (3 - 2t)`:
//!
//! - Linear: `t` is how far the pixel lies from `from` towards `to`, `0..=1`; the weight is `1 - S(t)`, and `0` when the
//!   two are the same point.
//! - Radial: `d` is the distance from the centre in the radii of the turned ellipse; a positive angle turns it from the
//!   `x` axis towards the `y` axis (clockwise on screen). The weight is `1` up to `i = 1 - feather / 100`, `0` from `1`,
//!   and `1 - S((d - i) / (1 - i))` between.
//! - Brush: see [`BrushRaster`].
//! - Picture: the bytes of a mask picture over the whole source (stretched when its ratio is another one), linear between
//!   the four around the position. Without its pixels it acts nowhere, inverted or not.
//! - An inverted mask has `1 - weight`.
//! - A range multiplies that by the weight of its [`RangePlane`], or by `1 -` it when the range is inverted; a colour
//!   range without a colour gives 0 either way.
//!
//! **What.** Each mask has one [`LocalTable`], made from its own values only, never from the global ones. The masks change a
//! pixel one after another in list order, in the wide range, before the global tone. Saturation is not per channel: the
//! masks add to the global value ([`MaskStage::saturation_at`]) and the colour stage applies the sum.
//!
//! Sharpness, noise, local contrast and surface detail ([`DetailValue`]) need the neighbours of a pixel, so the stage
//! only says how strong each is at a place ([`MaskStage::amount_at`]); the presence and detail stages apply it.

use std::collections::TryReserveError;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pr_core::edit::blob_store::{Blob, BlobKind};
use pr_core::edit::local::{
    BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, LOCAL_FEATHER_MAX, LOCALS_SCALE, MASK_ANGLE_LIMIT, MASK_RADIUS_MAX, Mask,
    MaskTone, Point, Range, RangeKind, Shape, Stroke,
};
use pr_core::sync::CancelToken;

use super::lut::{brighten, darken, inverse, linear_to_srgb, srgb_to_linear, white_balance_stops};
use super::range::RangePlane;
use super::render::{PARALLEL_MIN_PIXELS, for_each_band};
use super::wide::{LocalStage, RUN_PIXELS, WIDE_MAX, WIDE_WHITE, WideRun, change_each};
use super::{EXPOSURE_LIMIT, SLIDER_LIMIT};

/// Strengths of a table, `0` and `1` among them.
const STRENGTHS: usize = 17;
/// Wide levels from one node of a table to the next: every 8-bit value lands on a node.
const NODE_STEP: u16 = 64;
const NODES: usize = (WIDE_MAX / NODE_STEP) as usize + 1;
/// Full strength in the fixed point of [`LocalTable::apply`]: 256 steps from one table strength to the next.
const STRENGTH_ONE: u32 = (STRENGTHS as u32 - 1) * 256;

/// The shortest long side of a brush raster.
pub const RASTER_MIN_SIDE: i32 = 512;
/// The longest long side of a brush raster.
pub const RASTER_MAX_SIDE: i32 = 2048;

/// Most bytes of brush rasters and mask pictures a [`MaskStage`] holds, and so the plane cache keeps: eight masks of the
/// largest raster. What drawing on needs (two more bytes a pixel) is given up to stay inside.
pub const RASTER_CACHE_BYTES: usize = 32 << 20;

/// A box of a raster this small is computed pixel by pixel.
const LEAF_SIDE: usize = 8;
/// A stroke that changes this many pixels is covered strip by strip, on several threads.
const STRIPPED_PIXELS: usize = 1 << 16;
/// The rows of a strip. Fixed, so the pixels and the work of a stroke do not depend on the machine.
const STRIP_ROWS: usize = 32;
/// How near, in radii from the edge of the hardness or of the radius, a quickly measured distance does not decide.
const EDGE_DOUBT: f64 = 1e-9;
/// How near to half a level a value from a quickly measured distance does not decide.
const HALF_DOUBT: f64 = 1e-6;
/// A segment this far, in parts of the soft fall of its stroke, from an earlier one adds nothing that shows: at most 3
/// levels of 255.
const SAME_WITHIN: f64 = 1.0 / 128.0;
/// The same in raster pixels, for a hard stroke.
const SAME_WITHIN_PIXELS: f64 = 0.25;

/// `value.round() as i32` of a number inside `i32` (0 for a NaN) without the call of `round`, which is made for every
/// pixel and mask.
#[inline]
fn rounded(value: f64) -> i32 {
    let whole = value as i32;
    // Exact: what `value` has beyond its whole part.
    let rest = value - f64::from(whole);
    whole + i32::from(rest >= 0.5) - i32::from(rest <= -0.5)
}

fn smooth(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// `value` in parts of [`LOCALS_SCALE`] of `side` pixels, in pixels.
fn pixels(value: i32, side: f64) -> f64 {
    f64::from(value) * side / f64::from(LOCALS_SCALE)
}

/// A side of a picture, at least one pixel.
fn side(value: i32) -> f64 {
    f64::from(value.max(1))
}

/// A value of a mask that a stage with neighbours applies; the radius and threshold of that stage stay global.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailValue {
    /// Added to the sharpening amount.
    Sharpness,
    /// Added to the luminance noise reduction.
    Noise,
    /// Added to the local contrast.
    Clarity,
    /// Added to the surface detail.
    Texture,
}

impl DetailValue {
    fn of(self, tone: MaskTone) -> i32 {
        let value = match self {
            Self::Sharpness => tone.sharpness,
            Self::Noise => tone.noise,
            Self::Clarity => tone.clarity,
            Self::Texture => tone.texture,
        };
        value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT)
    }
}

/// Why a [`MaskStage`] cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaskError {
    /// A table or a brush raster cannot be allocated.
    Memory(TryReserveError),
    /// A mask with a range for which no plane was given; it is never drawn without its range.
    NoRangePlane,
}

impl fmt::Display for MaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => fmt::Display::fmt(error, f),
            Self::NoRangePlane => f.write_str("the range of a mask has no weights"),
        }
    }
}

impl std::error::Error for MaskError {}

impl From<TryReserveError> for MaskError {
    fn from(error: TryReserveError) -> Self {
        Self::Memory(error)
    }
}

/// The table of one mask: what a wide value becomes at every strength of the mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTable {
    /// Blue, green, red; in each [`STRENGTHS`] rows of [`NODES`] wide values.
    rows: Vec<u16>,
}

impl LocalTable {
    /// The table of `tone` (clamped first), or `None` when it changes no channel: saturation is not part of it.
    pub fn of(tone: MaskTone) -> Result<Option<Self>, TryReserveError> {
        let slider = |value: i32| value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        let exposure = tone.exposure.clamp(-EXPOSURE_LIMIT, EXPOSURE_LIMIT);
        let [temperature, tint] = [slider(tone.temperature), slider(tone.tint)];
        let shape = [tone.contrast, tone.highlights, tone.shadows, tone.whites, tone.blacks].map(slider);
        if exposure == 0 && temperature == 0 && tint == 0 && shape == [0; 5] {
            return Ok(None);
        }
        let [contrast, highlights, shadows, whites, blacks] = shape.map(|value| f64::from(value) / 100.0);
        let exposure = f64::from(exposure) / 100.0;
        let mut rows = Vec::new();
        rows.try_reserve_exact(3 * STRENGTHS * NODES)?;
        let linear: Vec<f64> = (0..=WIDE_MAX)
            .step_by(usize::from(NODE_STEP))
            .map(|input| srgb_to_linear(f64::from(input) / f64::from(WIDE_WHITE)))
            .collect();
        let balances = white_balance_stops(temperature, tint);
        for (channel, balance) in balances.into_iter().enumerate() {
            // A channel with the balance of an earlier one has its rows.
            if let Some(like) = balances[..channel].iter().position(|&earlier| earlier == balance) {
                let start = like * STRENGTHS * NODES;
                rows.extend_from_within(start..start + STRENGTHS * NODES);
                continue;
            }
            for step in 0..STRENGTHS {
                let strength = step as f64 / (STRENGTHS - 1) as f64;
                let curve = LocalCurve {
                    gain: ((exposure + balance) * strength).exp2(),
                    white: linear_to_srgb((exposure * strength).exp2()).max(1.0),
                    highlights: highlights * strength,
                    shadows: shadows * strength,
                    whites: whites * strength,
                    blacks: blacks * strength,
                    slope: 1.0 + contrast * strength,
                };
                rows.extend(linear.iter().map(|&input| {
                    let value = curve.at(input);
                    // Not negative, and clipped to the wide range first.
                    (value * f64::from(WIDE_WHITE)).round().min(f64::from(WIDE_MAX)) as u16
                }));
            }
        }
        Ok(Some(Self { rows }))
    }

    /// The wide values, blue first, of `bgr` at `strength` (`0..=1`) of the mask: linear between two strengths and two
    /// nodes. Never falls when a value rises.
    pub fn apply(&self, strength: f64, bgr: [u16; 3]) -> [u16; 3] {
        // In `0..=STRENGTH_ONE` (a NaN becomes 0).
        let weight = rounded(strength.clamp(0.0, 1.0) * f64::from(STRENGTH_ONE)) as u32;
        if weight == 0 {
            return bgr;
        }
        let row = (weight >> 8) as usize;
        let next_row = (row + 1).min(STRENGTHS - 1);
        let between_rows = weight & 255;
        let mut out = bgr;
        for (channel, value) in out.iter_mut().enumerate() {
            let input = (*value).min(WIDE_MAX);
            let node = usize::from(input / NODE_STEP);
            let next_node = (node + 1).min(NODES - 1);
            let rest = u32::from(input % NODE_STEP);
            let along = |row: usize| {
                let start = (channel * STRENGTHS + row) * NODES;
                u32::from(self.rows[start + node]) * (u32::from(NODE_STEP) - rest)
                    + u32::from(self.rows[start + next_node]) * rest
            };
            // At most 65280 * 64 * 256, inside `u32`.
            let sum = along(row) * (256 - between_rows) + along(next_row) * between_rows;
            let unit = u32::from(NODE_STEP) * 256;
            *value = u16::try_from((sum + unit / 2) / unit).unwrap_or(WIDE_MAX);
        }
        out
    }
}

/// One channel of a mask at one strength, over the whole wide range. The steps and their order are those of
/// [`super::lut`] without its tone curve, but nothing is clipped at white.
struct LocalCurve {
    gain: f64,
    /// The encoded value that the exposure alone gives white, at least 1.
    white: f64,
    highlights: f64,
    shadows: f64,
    whites: f64,
    blacks: f64,
    slope: f64,
}

impl LocalCurve {
    /// The encoded value (1 is white) of the linear value `input`. Never falls when `input` rises.
    fn at(&self, input: f64) -> f64 {
        let mut s = linear_to_srgb(input * self.gain);
        if self.highlights < 0.0 && s > 0.5 {
            let reach = 2.0 - 1.0 / (self.white - 0.5);
            let over = s - 0.5;
            s = 0.5 + over / (1.0 - reach * self.highlights * over);
        }
        let t = self.shadows.abs();
        if self.shadows > 0.0 {
            s = over_white(s, |s| 1.0 - darken(1.0 - s, t));
        } else if self.shadows < 0.0 {
            s = over_white(s, |s| 1.0 - inverse(darken, 1.0 - s, t));
        }
        let t = self.highlights.abs();
        if self.highlights < 0.0 {
            s = over_white(s, |s| darken(s, t));
        } else if self.highlights > 0.0 {
            s = over_white(s, |s| inverse(darken, s, t));
        }
        let t = self.blacks.abs();
        if self.blacks < 0.0 {
            s = over_white(s, |s| 1.0 - brighten(1.0 - s, t)).max(0.0);
        } else if self.blacks > 0.0 {
            s = over_white(s, |s| 1.0 - inverse(brighten, 1.0 - s, t)).max(0.0);
        }
        let t = self.whites.abs();
        if self.whites > 0.0 {
            s = over_white(s, |s| brighten(s, t));
        } else if self.whites < 0.0 {
            s = over_white(s, |s| inverse(brighten, s, t));
        }
        ((s - 0.5) * self.slope + 0.5).max(0.0)
    }
}

/// `step`, a curve on `0..=1`, continued above white by the same distance from white.
fn over_white(s: f64, step: impl Fn(f64) -> f64) -> f64 {
    if s <= 1.0 { step(s) } else { step(1.0) + (s - 1.0) }
}

/// Where one mask acts on a picture.
#[derive(Debug, Clone)]
pub struct MaskWeight {
    /// Shared with the stages built from this one.
    area: Arc<WeightArea>,
    invert: bool,
    range: Option<PlacedRange>,
}

/// The range of one mask on a source of one size.
#[derive(Debug, Clone)]
struct PlacedRange {
    plane: Arc<RangePlane>,
    /// The upright picture the positions are of; the plane may be of a smaller copy.
    source: (i32, i32),
    /// The factor is `base + slope * weight of the plane`.
    base: f64,
    slope: f64,
}

impl PlacedRange {
    fn of(range: &Range, plane: Arc<RangePlane>, source: (i32, i32)) -> Self {
        // Here, and only here, the range is turned: nothing sampled selects nothing, inverted or not.
        let (base, slope) = match &range.kind {
            RangeKind::Color { colors, .. } if colors.is_empty() => (0.0, 0.0),
            _ if range.invert => (1.0, -1.0),
            _ => (0.0, 1.0),
        };
        Self {
            plane,
            source,
            base,
            slope,
        }
    }

    fn at(&self, x: f64, y: f64) -> f64 {
        self.base + self.slope * sample_plane(self.plane.bytes(), self.plane.size(), self.source, x, y)
    }
}

#[derive(Debug, Clone)]
enum WeightArea {
    Linear {
        from: (f64, f64),
        along: (f64, f64),
    },
    Radial {
        center: (f64, f64),
        sin: f64,
        cos: f64,
        radii: (f64, f64),
        inner: f64,
    },
    /// Only the weights of a brush: 1 byte a pixel.
    Brush {
        source: (i32, i32),
        size: (usize, usize),
        mask: Vec<u8>,
    },
    /// A brush that changed from one stage to the next keeps what drawing on needs: 3 bytes a pixel.
    Painting(Box<BrushRaster>),
    /// The pixels of a mask picture, shared with the mask.
    Picture {
        source: (i32, i32),
        size: (usize, usize),
        pixels: Arc<Blob>,
    },
    /// The whole photo.
    All,
    /// Nowhere, inverted or not: a mask picture without its pixels.
    Nowhere,
}

impl WeightArea {
    /// Of a mask picture on an upright source of `width` x `height` pixels; [`Self::Nowhere`] when the pixels are not
    /// loaded or are not those of a mask, one byte a pixel.
    fn of_picture(pixels: Option<&Arc<Blob>>, width: i32, height: i32) -> Self {
        let Some(blob) = pixels.filter(|blob| blob.kind == BlobKind::Mask) else {
            return Self::Nowhere;
        };
        let (Ok(columns), Ok(rows)) = (usize::try_from(blob.shape.width), usize::try_from(blob.shape.height)) else {
            return Self::Nowhere;
        };
        if columns == 0 || rows == 0 || columns.checked_mul(rows) != Some(blob.pixels.len()) {
            return Self::Nowhere;
        }
        Self::Picture {
            source: (width.max(1), height.max(1)),
            size: (columns, rows),
            pixels: Arc::clone(blob),
        }
    }

    /// Bytes of the raster planes it holds.
    fn raster_bytes(&self) -> usize {
        match self {
            Self::Linear { .. } | Self::Radial { .. } | Self::All | Self::Nowhere => 0,
            Self::Brush { mask, .. } => mask.len(),
            Self::Painting(raster) => raster.mask.len() + raster.under.len() + raster.top.len(),
            Self::Picture { pixels, .. } => pixels.pixels.len(),
        }
    }
}

impl MaskWeight {
    /// Of a mask of `shape` on an upright source of `width` x `height` pixels. `Err` when a brush raster cannot be
    /// allocated.
    pub fn of(shape: &Shape, invert: bool, width: i32, height: i32) -> Result<Self, TryReserveError> {
        let (w, h) = (side(width), side(height));
        let place = |point: Point| (pixels(point.x, w) - 0.5, pixels(point.y, h) - 0.5);
        let area = match shape {
            Shape::Linear { from, to } => {
                let (from, to) = (place(*from), place(*to));
                WeightArea::Linear {
                    from,
                    along: (to.0 - from.0, to.1 - from.1),
                }
            }
            Shape::Radial {
                center,
                rx,
                ry,
                angle,
                feather,
            } => {
                let long = w.max(h);
                let radius = |value: i32| pixels(value.clamp(1, MASK_RADIUS_MAX), long);
                let angle = (f64::from((*angle).clamp(-MASK_ANGLE_LIMIT, MASK_ANGLE_LIMIT)) / 100.0).to_radians();
                let (sin, cos) = angle.sin_cos();
                WeightArea::Radial {
                    center: place(*center),
                    sin,
                    cos,
                    radii: (radius(*rx), radius(*ry)),
                    inner: 1.0 - f64::from((*feather).clamp(0, LOCAL_FEATHER_MAX)) / 100.0,
                }
            }
            Shape::Brush { strokes } => {
                let mut raster = BrushRaster::new(width, height)?;
                raster.update(strokes);
                WeightArea::Brush {
                    source: raster.source,
                    size: raster.size(),
                    mask: raster.mask,
                }
            }
            Shape::All => WeightArea::All,
            Shape::Picture(picture) => WeightArea::of_picture(picture.pixels.as_ref(), width, height),
        };
        Ok(Self {
            area: Arc::new(area),
            invert,
            range: None,
        })
    }

    /// The weight, `0..=1`, at the position `(x, y)` of the source.
    pub fn at(&self, x: f64, y: f64) -> f64 {
        let weight = match &*self.area {
            WeightArea::Linear { from, along } => {
                let length = along.0 * along.0 + along.1 * along.1;
                if length > 0.0 {
                    let t = ((x - from.0) * along.0 + (y - from.1) * along.1) / length;
                    1.0 - smooth(t.clamp(0.0, 1.0))
                } else {
                    0.0
                }
            }
            WeightArea::Radial {
                center,
                sin,
                cos,
                radii,
                inner,
            } => {
                let (dx, dy) = (x - center.0, y - center.1);
                let (u, v) = ((dx * cos + dy * sin) / radii.0, (dy * cos - dx * sin) / radii.1);
                let square = u * u + v * v;
                // Clear of both limits by far more than rounding, `hypot` cannot decide otherwise: it is left out.
                if square > 1.000_001 {
                    0.0
                } else if square < inner * inner * 0.999_999 {
                    1.0
                } else {
                    let d = u.hypot(v);
                    // In this order a feather of 0 (`inner` 1) never divides by zero.
                    if d >= 1.0 {
                        0.0
                    } else if d <= *inner {
                        1.0
                    } else {
                        1.0 - smooth((d - inner) / (1.0 - inner))
                    }
                }
            }
            WeightArea::Brush { source, size, mask } => sample_plane(mask, *size, *source, x, y),
            WeightArea::Painting(raster) => raster.sample(x, y),
            WeightArea::Picture { source, size, pixels } => sample_plane(&pixels.pixels, *size, *source, x, y),
            WeightArea::All => 1.0,
            WeightArea::Nowhere => return 0.0,
        };
        let weight = if self.invert { 1.0 - weight } else { weight };
        match &self.range {
            Some(range) => weight * range.at(x, y),
            None => weight,
        }
    }

    /// [`Self::at`] of each position of a run: `x`, `y` and `out` are equally long. A raster is looked up once a run, and
    /// its rows once for all pixels of one `y`.
    fn run(&self, x: &[f64], y: &[f64], out: &mut [f64]) {
        let places = x.iter().zip(y);
        let (plane, size, source) = match &*self.area {
            WeightArea::Brush { source, size, mask } => (mask.as_slice(), *size, *source),
            WeightArea::Painting(raster) => (raster.mask.as_slice(), raster.size(), raster.source),
            WeightArea::Picture { source, size, pixels } => (pixels.pixels.as_slice(), *size, *source),
            _ => {
                for (out, (&x, &y)) in out.iter_mut().zip(places) {
                    *out = self.at(x, y);
                }
                return;
            }
        };
        // A NaN is no position, so the first one is always placed.
        let (mut last, mut rows) = (f64::NAN, (0, 0, 0.0));
        for (out, (&x, &y)) in out.iter_mut().zip(places) {
            if y != last {
                last = y;
                rows = place_on_grid(y, source.1, size.1);
            }
            let weight = between_four(plane, size.0, place_on_grid(x, source.0, size.0), rows);
            let weight = if self.invert { 1.0 - weight } else { weight };
            *out = match &self.range {
                Some(range) => weight * range.at(x, y),
                None => weight,
            };
        }
    }
}

/// The masks of one photo that change something, placed on a source of one size.
#[derive(Debug, Clone, Default)]
pub struct MaskStage {
    size: (i32, i32),
    masks: Vec<PlacedMask>,
    cost: BuildCost,
}

#[derive(Debug, Clone)]
struct PlacedMask {
    source: Arc<Mask>,
    weight: MaskWeight,
    table: Option<Arc<LocalTable>>,
    saturation: i32,
}

/// What building a [`MaskStage`] had to compute; what it took over from the stage before is not counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuildCost {
    /// Tables built.
    pub tables: usize,
    /// Weights placed or drawn; a mask picture only takes the pixels of its mask and is not counted.
    pub weights: usize,
    /// [`BrushRaster::work`] of the brushes drawn or drawn on.
    pub drawing: u64,
}

impl MaskStage {
    /// The masks that are on and have a value, for an upright source of `width` x `height` pixels. `Err` when a table or a
    /// brush raster cannot be allocated.
    pub fn new(masks: &[Arc<Mask>], width: i32, height: i32) -> Result<Self, MaskError> {
        Self::default().update(masks, width, height)
    }

    /// [`Self::new`] of `masks`, taking over from this stage what did not change: the table of a mask with the same values,
    /// the weight of a mask with the same shape on the same size, and, of a brush that gained a point or a stroke, the
    /// raster to draw on.
    pub fn update(&self, masks: &[Arc<Mask>], width: i32, height: i32) -> Result<Self, MaskError> {
        self.update_ranged(masks, width, height, &|_| None)
    }

    /// [`Self::update`] of masks that may have a range; `planes` gives the weights of each kind of them.
    pub fn update_ranged(
        &self,
        masks: &[Arc<Mask>],
        width: i32,
        height: i32,
        planes: &dyn Fn(&RangeKind) -> Option<Arc<RangePlane>>,
    ) -> Result<Self, MaskError> {
        let size = (width, height);
        let mut placed = Vec::new();
        let mut cost = BuildCost::default();
        for mask in masks {
            if !mask.on {
                continue;
            }
            // Saturation and the values of the neighbourhood stages are not part of a table.
            let values = |tone: MaskTone| MaskTone {
                saturation: 0,
                sharpness: 0,
                noise: 0,
                clarity: 0,
                texture: 0,
                ..tone
            };
            let same = self
                .masks
                .iter()
                .find(|old| values(old.source.tone) == values(mask.tone));
            let table = match same {
                Some(old) => old.table.clone(),
                None => {
                    let table = LocalTable::of(mask.tone)?.map(Arc::new);
                    cost.tables += usize::from(table.is_some());
                    table
                }
            };
            let saturation = mask.tone.saturation.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
            let detail = [
                DetailValue::Sharpness,
                DetailValue::Noise,
                DetailValue::Clarity,
                DetailValue::Texture,
            ]
            .iter()
            .any(|value| value.of(mask.tone) != 0);
            if table.is_none() && saturation == 0 && !detail {
                continue;
            }
            let mut weight = self.weight_of(mask, size, &mut cost)?;
            if let Some(range) = &mask.range {
                let plane = planes(&range.kind).ok_or(MaskError::NoRangePlane)?;
                weight.range = Some(PlacedRange::of(range, plane, size));
            }
            placed.push(PlacedMask {
                source: Arc::clone(mask),
                weight,
                table,
                saturation,
            });
        }
        self.keep_within_budget(&mut placed)?;
        Ok(Self {
            size,
            masks: placed,
            cost,
        })
    }

    fn weight_of(&self, mask: &Mask, size: (i32, i32), cost: &mut BuildCost) -> Result<MaskWeight, TryReserveError> {
        // Weights of another size cannot be used.
        let old: &[PlacedMask] = if self.size == size { &self.masks } else { &[] };
        let invert = mask.invert;
        // Before the takeover: equal pictures may differ in whether their pixels are loaded.
        if let Shape::Picture(picture) = &mask.shape {
            let area = WeightArea::of_picture(picture.pixels.as_ref(), size.0, size.1);
            return Ok(MaskWeight {
                area: Arc::new(area),
                invert,
                range: None,
            });
        }
        if let Some(old) = old.iter().find(|old| old.source.shape == mask.shape) {
            let area = Arc::clone(&old.weight.area);
            return Ok(MaskWeight {
                area,
                invert,
                range: None,
            });
        }
        cost.weights += 1;
        let (width, height) = size;
        let Shape::Brush { strokes } = &mask.shape else {
            return MaskWeight::of(&mask.shape, invert, width, height);
        };
        let painted = old.iter().find(|old| repaints(&old.source.shape, strokes));
        let mut raster = match painted.map(|old| &*old.weight.area) {
            Some(WeightArea::Painting(raster)) => raster.try_clone()?,
            _ => BrushRaster::new(width, height)?,
        };
        let before = raster.work();
        raster.update(strokes);
        cost.drawing = cost.drawing.saturating_add(raster.work() - before);
        let area = if painted.is_some() {
            WeightArea::Painting(Box::new(raster))
        } else {
            WeightArea::Brush {
                source: raster.source,
                size: raster.size(),
                mask: raster.mask,
            }
        };
        Ok(MaskWeight {
            area: Arc::new(area),
            invert,
            range: None,
        })
    }

    /// Turns painted rasters of `placed` into their weights alone until they hold at most [`RASTER_CACHE_BYTES`]:
    /// those taken over from this stage first, so the brush being painted keeps what it draws on.
    fn keep_within_budget(&self, placed: &mut [PlacedMask]) -> Result<(), TryReserveError> {
        let mut held = held_bytes(placed);
        for drawn_too in [false, true] {
            for mask in placed.iter_mut() {
                if held <= RASTER_CACHE_BYTES {
                    return Ok(());
                }
                let WeightArea::Painting(raster) = &*mask.weight.area else {
                    continue;
                };
                let taken_over = || {
                    self.masks
                        .iter()
                        .any(|old| Arc::ptr_eq(&old.weight.area, &mask.weight.area))
                };
                if !drawn_too && !taken_over() {
                    continue;
                }
                let mut weights = Vec::new();
                weights.try_reserve_exact(raster.mask.len())?;
                weights.extend_from_slice(&raster.mask);
                let given_up = raster.under.len() + raster.top.len();
                let area = WeightArea::Brush {
                    source: raster.source,
                    size: raster.size(),
                    mask: weights,
                };
                mask.weight.area = Arc::new(area);
                held = held.saturating_sub(given_up);
            }
        }
        Ok(())
    }

    /// Bytes of the brush rasters and mask pictures this stage holds; pixels that several masks share count once.
    pub fn raster_bytes(&self) -> usize {
        held_bytes(&self.masks)
    }

    /// Bytes of the range planes this stage holds; one that several masks share counts once. They are not part of
    /// [`Self::raster_bytes`], so that they never take from a brush what it draws on.
    pub fn range_bytes(&self) -> usize {
        let mut seen: Vec<&Arc<RangePlane>> = Vec::new();
        for range in self.masks.iter().filter_map(|mask| mask.weight.range.as_ref()) {
            if !seen.iter().any(|plane| Arc::ptr_eq(plane, &range.plane)) {
                seen.push(&range.plane);
            }
        }
        seen.iter().map(|plane| plane.bytes().len()).sum()
    }

    /// What [`Self::new`] or [`Self::update`] computed for this stage.
    pub fn cost(&self) -> BuildCost {
        self.cost
    }

    /// No mask changes anything.
    pub fn is_empty(&self) -> bool {
        self.masks.is_empty()
    }

    /// A mask changes pixels on its own, by their tone or their saturation.
    pub fn paints(&self) -> bool {
        self.masks
            .iter()
            .any(|mask| mask.table.is_some() || mask.saturation != 0)
    }

    /// Some mask adds to `value` or takes from it.
    pub fn asks(&self, value: DetailValue) -> bool {
        self.masks.iter().any(|mask| value.of(mask.source.tone) != 0)
    }

    /// Some mask adds to `value`, so its stage is needed where the global value is 0.
    pub fn raises(&self, value: DetailValue) -> bool {
        self.masks.iter().any(|mask| value.of(mask.source.tone) > 0)
    }

    /// The strength of `value` at the position `(x, y)` of the source: `global` plus every mask's value by its weight,
    /// rounded and inside `min..=max` (`min <= max`).
    pub fn amount_at(&self, value: DetailValue, global: i32, x: f64, y: f64, (min, max): (i32, i32)) -> i32 {
        let local: f64 = self
            .masks
            .iter()
            .filter(|mask| value.of(mask.source.tone) != 0)
            .map(|mask| mask.weight.at(x, y) * f64::from(value.of(mask.source.tone)))
            .sum();
        // Clamped first: the limits are whole, so rounding stays inside them.
        rounded((f64::from(global) + local).clamp(f64::from(min), f64::from(max)))
    }

    /// [`Self::amount_at`] of each position of a run: `x`, `y` and `out` are equally long.
    pub(super) fn amounts(
        &self,
        value: DetailValue,
        global: i32,
        (x, y): (&[f64], &[f64]),
        (min, max): (i32, i32),
        out: &mut [i32],
    ) {
        let parts = out
            .chunks_mut(RUN_PIXELS)
            .zip(x.chunks(RUN_PIXELS).zip(y.chunks(RUN_PIXELS)));
        for (out, (x, y)) in parts {
            // Added mask by mask, so each pixel has its terms in the order of `amount_at`.
            let (mut local, mut weights) = ([0.0; RUN_PIXELS], [0.0; RUN_PIXELS]);
            for mask in &self.masks {
                let added = value.of(mask.source.tone);
                if added == 0 {
                    continue;
                }
                mask.weight.run(x, y, &mut weights[..out.len()]);
                for (local, &weight) in local.iter_mut().zip(&weights) {
                    *local += weight * f64::from(added);
                }
            }
            for (out, &local) in out.iter_mut().zip(&local) {
                *out = rounded((f64::from(global) + local).clamp(f64::from(min), f64::from(max)));
            }
        }
    }

    /// What decides the noise reduction of the masks: equal for two stages that take the same noise from a picture, and
    /// not 0; 0 when no mask asks for any.
    pub(super) fn noise_key(&self) -> u64 {
        if !self.asks(DetailValue::Noise) {
            return 0;
        }
        let mut hasher = DefaultHasher::new();
        for mask in &self.masks {
            let noise = DetailValue::Noise.of(mask.source.tone);
            if noise != 0 {
                let source = &mask.source;
                // A picture hashes the same with and without its pixels.
                let nowhere = matches!(*mask.weight.area, WeightArea::Nowhere);
                (&source.shape, source.invert, &source.range, noise, nowhere).hash(&mut hasher);
            }
        }
        hasher.finish() | 1
    }

    /// The saturation at the position `(x, y)` of the source: `global` plus every mask's value by its weight, inside
    /// `-100..=100`.
    pub fn saturation_at(&self, global: i32, x: f64, y: f64) -> i32 {
        let local: f64 = self
            .masks
            .iter()
            .filter(|mask| mask.saturation != 0)
            .map(|mask| mask.weight.at(x, y) * f64::from(mask.saturation))
            .sum();
        let limit = f64::from(SLIDER_LIMIT);
        rounded((f64::from(global) + local).clamp(-limit, limit))
    }
}

impl LocalStage for MaskStage {
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3] {
        self.masks.iter().fold(bgr, |bgr, mask| match &mask.table {
            Some(table) => table.apply(mask.weight.at(x, y), bgr),
            None => bgr,
        })
    }

    fn apply_run(&self, x: &[f64], y: &[f64], bgr: &mut WideRun) {
        for mask in &self.masks {
            let Some(table) = &mask.table else {
                continue;
            };
            let mut weights = [0.0; RUN_PIXELS];
            mask.weight.run(x, y, &mut weights);
            change_each(bgr, &weights[..x.len()], |bgr, &weight| table.apply(weight, bgr));
        }
    }
}

/// [`WeightArea::raster_bytes`] of all `masks`, the pixels of a picture counted once.
fn held_bytes(masks: &[PlacedMask]) -> usize {
    let mut pictures: Vec<&Arc<Blob>> = Vec::new();
    let mut held = 0;
    for mask in masks {
        if let WeightArea::Picture { pixels, .. } = &*mask.weight.area {
            if pictures.iter().any(|seen| Arc::ptr_eq(seen, pixels)) {
                continue;
            }
            pictures.push(pixels);
        }
        held += mask.weight.area.raster_bytes();
    }
    held
}

/// `strokes` begin with the first stroke of the brush `shape`, grown or shortened.
fn repaints(shape: &Shape, strokes: &[Arc<Stroke>]) -> bool {
    let Shape::Brush { strokes: before } = shape else {
        return false;
    };
    before
        .first()
        .zip(strokes.first())
        .is_some_and(|(before, first)| continues(before, first) || continues(first, before))
}

/// Whether a point of a stroke of `radius` lies far enough, a quarter of the radius, from the point kept before it on a
/// source of `source` (width, height) pixels. Points nearer than that are neither drawn nor worth storing.
pub fn keeps_point(last: Point, next: Point, radius: i32, source: (i32, i32)) -> bool {
    let (w, h) = (side(source.0), side(source.1));
    let dx = pixels(next.x, w) - pixels(last.x, w);
    let dy = pixels(next.y, h) - pixels(last.y, h);
    dx.hypot(dy) >= pixels(radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX), w.max(h)) / 4.0
}

/// The weights of a brush mask on a grid over the whole source, its long side that of the source inside
/// [`RASTER_MIN_SIDE`]`..=`[`RASTER_MAX_SIDE`].
///
/// A stroke is the line through its points (those [`keeps_point`] keeps). At the distance `x` in radii from it the stroke
/// has `1` up to its hardness, `0` from `1` and a smooth fall between, all times its flow; the flow therefore does not
/// build up inside one stroke. The strokes are applied in order: painting `m += s (1 - m)`, erasing `m *= 1 - s`.
///
/// A piece of a stroke whose two ends lie within 1/128 of the soft fall (at least a quarter of a pixel) of an
/// earlier piece of the same stroke is not drawn: a brush scrubbed to and fro would otherwise cost every pass at every
/// pixel.
#[derive(Debug, Clone)]
pub struct BrushRaster {
    source: (i32, i32),
    width: usize,
    height: usize,
    /// All strokes.
    mask: Vec<u8>,
    /// All strokes but the last.
    under: Vec<u8>,
    /// The last stroke alone.
    top: Vec<u8>,
    drawn: Vec<Arc<Stroke>>,
    /// The last point of the last stroke that was drawn.
    tip: Option<Point>,
    /// The pieces of the last stroke that were drawn.
    kept: Vec<Segment>,
    /// Holds every pixel of the last stroke.
    touched: PixelBox,
    work: u64,
}

/// The pixels `left..right` x `top..bottom` of a raster.
#[derive(Debug, Clone, Copy, Default)]
struct PixelBox {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl PixelBox {
    fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    fn joined(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    /// The place of each of its rows in a raster `width` pixels wide.
    fn rows(self, width: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
        let columns = if self.is_empty() { 0..0 } else { self.left..self.right };
        let rows = if self.is_empty() { 0..0 } else { self.top..self.bottom };
        rows.map(move |row| row * width + columns.start..row * width + columns.end)
    }
}

/// A piece of a stroke, in raster pixels; the two ends may be the same.
#[derive(Debug, Clone, Copy)]
struct Segment {
    from: (f64, f64),
    to: (f64, f64),
}

impl Segment {
    fn distance(&self, x: f64, y: f64) -> f64 {
        let along = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        let length = along.0 * along.0 + along.1 * along.1;
        let t = if length > 0.0 {
            (((x - self.from.0) * along.0 + (y - self.from.1) * along.1) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (x - self.from.0 - t * along.0).hypot(y - self.from.1 - t * along.1)
    }
}

/// The round end of a stroke.
#[derive(Debug, Clone, Copy)]
struct Tip {
    /// In raster pixels.
    radius: f64,
    /// `0..=1`.
    hardness: f64,
    /// `0..=1`.
    flow: f64,
}

impl Tip {
    fn is_full_at(&self, distance: f64) -> bool {
        let x = distance / self.radius;
        x < 1.0 && x <= self.hardness
    }

    /// The share of a pixel at `distance` from the stroke, `0..=255`.
    fn value(&self, distance: f64) -> u8 {
        let x = distance / self.radius;
        let share = if x >= 1.0 {
            0.0
        } else if x <= self.hardness {
            1.0
        } else {
            1.0 - smooth((x - self.hardness) / (1.0 - self.hardness))
        };
        // In `0..=255`.
        (share * self.flow * 255.0).round() as u8
    }

    /// [`Self::value`] of the distance to the nearest of `near` (not empty) from `(x, y)`, whose square is about
    /// `square`. That square settles it without `hypot` unless the value lies on an edge or between two levels.
    #[inline]
    fn value_near(&self, square: f64, near: &[Reach], x: f64, y: f64) -> u8 {
        let share_at = square.sqrt() / self.radius;
        if (share_at - 1.0).abs() > EDGE_DOUBT && (share_at - self.hardness).abs() > EDGE_DOUBT {
            if share_at >= 1.0 {
                return 0;
            }
            let share = if share_at <= self.hardness {
                1.0
            } else {
                1.0 - smooth((share_at - self.hardness) / (1.0 - self.hardness))
            };
            let level = share * self.flow * 255.0;
            // In `0..=255`, so what follows the whole part is exact.
            if (level - f64::from(level as u8) - 0.5).abs() > HALF_DOUBT {
                return rounded(level) as u8;
            }
        }
        let distance = near
            .iter()
            .map(|reach| reach.segment.distance(x, y))
            .fold(f64::INFINITY, f64::min);
        self.value(distance)
    }
}

/// A [`Segment`] with what measuring against it again and again needs.
#[derive(Debug, Clone, Copy)]
struct Reach {
    segment: Segment,
    along: (f64, f64),
    /// 1 over the square of the length; 0 of a point.
    per_length: f64,
}

impl Reach {
    fn of(segment: Segment) -> Self {
        let along = (segment.to.0 - segment.from.0, segment.to.1 - segment.from.1);
        let length = along.0 * along.0 + along.1 * along.1;
        Self {
            segment,
            along,
            per_length: if length > 0.0 { length.recip() } else { 0.0 },
        }
    }

    /// The square of [`Segment::distance`], but for rounding.
    #[inline]
    fn square(&self, x: f64, y: f64) -> f64 {
        let (dx, dy) = (x - self.segment.from.0, y - self.segment.from.1);
        let t = ((dx * self.along.0 + dy * self.along.1) * self.per_length).clamp(0.0, 1.0);
        let (u, v) = (dx - t * self.along.0, dy - t * self.along.1);
        u * u + v * v
    }
}

/// Covers one strip of a raster: `rows`, whole rows of `width` pixels, the first of them row `first`.
struct Strip<'a> {
    rows: &'a mut [u8],
    first: usize,
    width: usize,
    tip: Tip,
    /// The segments of the boxes being covered, a box after the one that holds it.
    near: Vec<Reach>,
    /// Scratch: the distances of one box.
    distances: Vec<f64>,
    work: u64,
}

impl Strip<'_> {
    /// Raises the pixels of `area` (not empty, inside the strip) to what the stroke of `near[from..]` gives. A box is cut
    /// into halves or quarters until few segments can be the nearest of any of its pixels, so thousands of wide segments
    /// do not each visit every pixel.
    fn cover(&mut self, area: PixelBox, from: usize) {
        let (columns, rows) = (area.right - area.left, area.bottom - area.top);
        // The middle of the pixel centres, and how far the furthest of them lies from it.
        let x = (area.left + area.right) as f64 / 2.0;
        let y = (area.top + area.bottom) as f64 / 2.0;
        let reach = ((columns - 1) as f64 / 2.0).hypot((rows - 1) as f64 / 2.0) + 1e-6;
        let count = self.near.len() - from;
        self.distances.clear();
        self.distances
            .extend(self.near[from..].iter().map(|segment| segment.square(x, y).sqrt()));
        self.work = self.work.saturating_add(count as u64);
        let nearest = self.distances.iter().copied().fold(f64::INFINITY, f64::min);
        if nearest - reach >= self.tip.radius {
            return;
        }
        if self.tip.is_full_at(nearest + reach) {
            let full = self.tip.value(0.0);
            for row in area.top - self.first..area.bottom - self.first {
                for pixel in &mut self.rows[row * self.width..][area.left..area.right] {
                    *pixel = (*pixel).max(full);
                }
            }
            return;
        }
        // A pixel's nearest segment is at most this far from the middle, and no segment beyond it reaches a pixel.
        let limit = (nearest + 2.0 * reach).min(self.tip.radius + reach);
        let own = self.near.len();
        for (at, &distance) in self.distances.iter().enumerate() {
            if distance <= limit {
                let segment = self.near[from + at];
                self.near.push(segment);
            }
        }
        if columns <= LEAF_SIDE && rows <= LEAF_SIDE {
            self.cover_pixels(area, own);
        } else {
            // A side less than half the other is left whole: a strip is far wider than high.
            let middle_column = if 2 * columns <= rows {
                area.right
            } else {
                area.left + columns.div_ceil(2)
            };
            let middle_row = if 2 * rows <= columns {
                area.bottom
            } else {
                area.top + rows.div_ceil(2)
            };
            for (top, bottom) in [(area.top, middle_row), (middle_row, area.bottom)] {
                for (left, right) in [(area.left, middle_column), (middle_column, area.right)] {
                    let part = PixelBox {
                        left,
                        top,
                        right,
                        bottom,
                    };
                    if !part.is_empty() {
                        self.cover(part, own);
                    }
                }
            }
        }
        self.near.truncate(own);
    }

    /// [`Self::cover`] of a box of at most [`LEAF_SIDE`] pixels a side, pixel by pixel.
    fn cover_pixels(&mut self, area: PixelBox, from: usize) {
        let near = &self.near[from..];
        let columns = area.right - area.left;
        let xs: [f64; LEAF_SIDE] = std::array::from_fn(|at| (area.left + at) as f64 + 0.5);
        for row in area.top..area.bottom {
            let y = row as f64 + 0.5;
            // All of a row at once, so the compiler can measure several pixels in one instruction.
            let mut squares = [f64::INFINITY; LEAF_SIDE];
            for segment in near {
                for (square, &x) in squares.iter_mut().zip(&xs) {
                    let other = segment.square(x, y);
                    *square = if other < *square { other } else { *square };
                }
            }
            let start = (row - self.first) * self.width + area.left;
            for ((pixel, &square), &x) in self.rows[start..start + columns].iter_mut().zip(&squares).zip(&xs) {
                *pixel = (*pixel).max(self.tip.value_near(square, near, x, y));
            }
        }
        self.work = self
            .work
            .saturating_add((near.len() * columns * (area.bottom - area.top)) as u64);
    }
}

impl BrushRaster {
    /// An empty raster for an upright source of `width` x `height` pixels.
    pub fn new(width: i32, height: i32) -> Result<Self, TryReserveError> {
        let source = (width.max(1), height.max(1));
        let long = source.0.max(source.1);
        let target = long.clamp(RASTER_MIN_SIDE, RASTER_MAX_SIDE);
        let scaled = |side: i32| {
            let rounded = (i64::from(side) * i64::from(target) + i64::from(long) / 2) / i64::from(long);
            // At most `target`, as `side` is at most `long`.
            usize::try_from(rounded.max(1)).unwrap_or(1)
        };
        let (width, height) = (scaled(source.0), scaled(source.1));
        let plane = || -> Result<Vec<u8>, TryReserveError> {
            let mut plane = Vec::new();
            plane.try_reserve_exact(width * height)?;
            plane.resize(width * height, 0);
            Ok(plane)
        };
        Ok(Self {
            source,
            width,
            height,
            mask: plane()?,
            under: plane()?,
            top: plane()?,
            drawn: Vec::new(),
            tip: None,
            kept: Vec::new(),
            touched: PixelBox::default(),
            work: 0,
        })
    }

    /// A copy; `Err` instead of an abort when a plane cannot be allocated.
    fn try_clone(&self) -> Result<Self, TryReserveError> {
        let copy = |plane: &[u8]| -> Result<Vec<u8>, TryReserveError> {
            let mut copy = Vec::new();
            copy.try_reserve_exact(plane.len())?;
            copy.extend_from_slice(plane);
            Ok(copy)
        };
        Ok(Self {
            source: self.source,
            width: self.width,
            height: self.height,
            mask: copy(&self.mask)?,
            under: copy(&self.under)?,
            top: copy(&self.top)?,
            drawn: self.drawn.clone(),
            tip: self.tip,
            kept: self.kept.clone(),
            touched: self.touched,
            work: self.work,
        })
    }

    /// Width and height of the raster.
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The weights, `0..=255`, row by row.
    pub fn bytes(&self) -> &[u8] {
        &self.mask
    }

    /// Segments measured against since [`Self::new`]: the measure of what drawing costs.
    pub fn work(&self) -> u64 {
        self.work
    }

    /// Draws `strokes`. Strokes already drawn (the same [`Arc`]) are kept; a last stroke that only gained points is drawn
    /// from its new points; anything else starts again. The bytes are those of a new raster of `strokes`.
    pub fn update(&mut self, strokes: &[Arc<Stroke>]) {
        let same = self
            .drawn
            .iter()
            .zip(strokes)
            .take_while(|(drawn, stroke)| Arc::ptr_eq(drawn, stroke))
            .count();
        let mut next = same;
        if same < self.drawn.len() {
            let grown = same + 1 == self.drawn.len()
                && strokes
                    .get(same)
                    .is_some_and(|stroke| continues(&self.drawn[same], stroke));
            if grown {
                let from = self.drawn[same].points.len();
                self.drawn[same] = Arc::clone(&strokes[same]);
                self.draw(&strokes[same], from);
                next = same + 1;
            } else {
                self.clear();
                next = 0;
            }
        }
        for stroke in strokes.iter().skip(next) {
            self.begin();
            self.drawn.push(Arc::clone(stroke));
            self.draw(stroke, 0);
        }
    }

    /// The weight, `0..=1`, at the position `(x, y)` of the source, linear between the four pixels around it.
    pub fn sample(&self, x: f64, y: f64) -> f64 {
        sample_plane(&self.mask, self.size(), self.source, x, y)
    }

    fn clear(&mut self) {
        self.mask.fill(0);
        self.under.fill(0);
        self.top.fill(0);
        self.drawn.clear();
        self.tip = None;
        self.kept.clear();
        self.touched = PixelBox::default();
    }

    /// Puts the last stroke under the next one.
    fn begin(&mut self) {
        for row in self.touched.rows(self.width) {
            self.under[row.clone()].copy_from_slice(&self.mask[row.clone()]);
            self.top[row].fill(0);
        }
        self.tip = None;
        self.kept.clear();
        self.touched = PixelBox::default();
    }

    /// Adds the points of `stroke`, the last one, from index `from`.
    fn draw(&mut self, stroke: &Stroke, from: usize) {
        let radius = stroke.radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        let tip = Tip {
            radius: pixels(radius, self.width.max(self.height) as f64),
            hardness: f64::from(stroke.hardness.clamp(0, 100)) / 100.0,
            flow: f64::from(stroke.flow.clamp(1, 100)) / 100.0,
        };
        let (width, height) = (self.width as f64, self.height as f64);
        let place = |point: Point| (pixels(point.x, width), pixels(point.y, height));
        let same_within = (tip.radius * (1.0 - tip.hardness) * SAME_WITHIN).max(SAME_WITHIN_PIXELS);
        let mut segments = Vec::new();
        for &point in stroke.points.iter().skip(from) {
            let start = match self.tip {
                None => point,
                Some(last) if keeps_point(last, point, radius, self.source) => last,
                Some(_) => continue,
            };
            self.tip = Some(point);
            let segment = Segment {
                from: place(start),
                to: place(point),
            };
            if !self.is_drawn(&segment, same_within) {
                self.kept.push(segment);
                segments.push(segment);
            }
        }
        let changed = segments.iter().fold(PixelBox::default(), |changed, segment| {
            changed.joined(self.reach_of(segment, tip.radius))
        });
        if changed.is_empty() {
            return;
        }
        self.cover(changed, &segments, tip);
        self.touched = self.touched.joined(changed);
        for row in changed.rows(self.width) {
            let under = self.under[row.clone()].iter().zip(&self.top[row.clone()]);
            for (mask, (&under, &top)) in self.mask[row].iter_mut().zip(under) {
                *mask = composed(under, top, stroke.erase);
            }
        }
    }

    /// Both ends of `segment` lie within `distance` of one kept piece, so all of it does.
    fn is_drawn(&mut self, segment: &Segment, distance: f64) -> bool {
        // The newest first: a scrubbing brush comes back to them.
        let found = self.kept.iter().rev().position(|kept| {
            kept.distance(segment.from.0, segment.from.1) <= distance
                && kept.distance(segment.to.0, segment.to.1) <= distance
        });
        let looked = found.map_or(self.kept.len(), |at| at + 1);
        self.work = self.work.saturating_add(looked as u64);
        found.is_some()
    }

    /// The pixels whose centres may lie within `radius` of `segment`.
    fn reach_of(&self, segment: &Segment, radius: f64) -> PixelBox {
        // Clipped to the raster first, so the conversions cannot truncate.
        let inside = |value: f64, side: usize| value.clamp(0.0, side as f64) as usize;
        let low = |a: f64, b: f64, side: usize| inside((a.min(b) - radius).floor(), side);
        let high = |a: f64, b: f64, side: usize| inside((a.max(b) + radius).ceil(), side);
        PixelBox {
            left: low(segment.from.0, segment.to.0, self.width),
            top: low(segment.from.1, segment.to.1, self.height),
            right: high(segment.from.0, segment.to.0, self.width),
            bottom: high(segment.from.1, segment.to.1, self.height),
        }
    }

    /// Raises `top` in `area` (not empty) to what the stroke of `segments` gives. A large area is cut into strips of
    /// [`STRIP_ROWS`] rows that several threads cover.
    fn cover(&mut self, area: PixelBox, segments: &[Segment], tip: Tip) {
        let width = self.width;
        let reaches: Vec<Reach> = segments.iter().map(|&segment| Reach::of(segment)).collect();
        let large = (area.right - area.left) * (area.bottom - area.top) >= STRIPPED_PIXELS;
        let strip = if large { STRIP_ROWS } else { area.bottom - area.top };
        let work = AtomicU64::new(0);
        let cover = |first_strip: usize, rows: &mut [u8]| {
            for (index, rows) in rows.chunks_mut(strip * width).enumerate() {
                let first = area.top + (first_strip + index) * strip;
                let part = PixelBox {
                    top: first,
                    bottom: first + rows.len() / width,
                    ..area
                };
                let mut strip = Strip {
                    rows,
                    first,
                    width,
                    tip,
                    near: reaches.clone(),
                    distances: Vec::new(),
                    work: 0,
                };
                strip.cover(part, 0);
                work.fetch_add(strip.work, Ordering::Relaxed);
            }
        };
        let rows = &mut self.top[area.top * width..area.bottom * width];
        // A pixel of a brush costs far more than one of a picture: every large area is worth the threads.
        let pixels = if large { PARALLEL_MIN_PIXELS } else { 0 };
        for_each_band(rows, strip * width, pixels, &CancelToken::new(), cover);
        self.work = self.work.saturating_add(work.into_inner());
    }
}

/// Where the position `position` of a side of `source` pixels lies on a side of `raster` weights: the two weights it is
/// between, and how far from the first.
#[inline]
fn place_on_grid(position: f64, source: i32, raster: usize) -> (usize, usize, f64) {
    let at = (position + 0.5) * raster as f64 / f64::from(source) - 0.5;
    let at = at.clamp(0.0, (raster - 1) as f64);
    // Not negative and below `raster`.
    let first = at as usize;
    (first, (first + 1).min(raster - 1), at - first as f64)
}

/// The weight, `0..=1`, between the four weights of a raster `width` wide that two [`place_on_grid`] name.
#[inline]
fn between_four(
    mask: &[u8],
    width: usize,
    (left, right, across): (usize, usize, f64),
    (top, bottom, down): (usize, usize, f64),
) -> f64 {
    let row = |row: usize| {
        let at = |column: usize| f64::from(mask[row * width + column]);
        at(left) + (at(right) - at(left)) * across
    };
    (row(top) + (row(bottom) - row(top)) * down) / 255.0
}

/// The weight, `0..=1`, of a raster of `width` x `height` weights at the position `(x, y)` of its `source`.
fn sample_plane(mask: &[u8], (width, height): (usize, usize), source: (i32, i32), x: f64, y: f64) -> f64 {
    let across = place_on_grid(x, source.0, width);
    between_four(mask, width, across, place_on_grid(y, source.1, height))
}

/// `stroke` is `drawn` with more points.
fn continues(drawn: &Stroke, stroke: &Stroke) -> bool {
    drawn.radius == stroke.radius
        && drawn.hardness == stroke.hardness
        && drawn.flow == stroke.flow
        && drawn.erase == stroke.erase
        && stroke.points.starts_with(&drawn.points)
}

/// A stroke's share `top` painted over, or erased from, `under`.
fn composed(under: u8, top: u8, erase: bool) -> u8 {
    let (under, top) = (u32::from(under), u32::from(top));
    let value = if erase {
        (under * (255 - top) + 127) / 255
    } else {
        under + (top * (255 - under) + 127) / 255
    };
    u8::try_from(value).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod table_tests {
    use super::*;

    #[test]
    fn the_rows_are_those_of_every_channel_computed_alone() {
        for (temperature, tint) in [(0, 0), (20, 0), (0, -30), (20, -30)] {
            let tone = MaskTone {
                exposure: 60,
                temperature,
                tint,
                contrast: 20,
                highlights: -30,
                shadows: 40,
                whites: 10,
                blacks: -15,
                ..MaskTone::default()
            };
            let mut expected = Vec::new();
            for balance in white_balance_stops(temperature, tint) {
                for step in 0..STRENGTHS {
                    let strength = step as f64 / (STRENGTHS - 1) as f64;
                    let curve = LocalCurve {
                        gain: ((0.6 + balance) * strength).exp2(),
                        white: linear_to_srgb((0.6 * strength).exp2()).max(1.0),
                        highlights: -0.3 * strength,
                        shadows: 0.4 * strength,
                        whites: 0.1 * strength,
                        blacks: -0.15 * strength,
                        slope: 1.0 + 0.2 * strength,
                    };
                    for input in (0..=WIDE_MAX).step_by(usize::from(NODE_STEP)) {
                        let linear = srgb_to_linear(f64::from(input) / f64::from(WIDE_WHITE));
                        let value = curve.at(linear) * f64::from(WIDE_WHITE);
                        expected.push(value.round().min(f64::from(WIDE_MAX)) as u16);
                    }
                }
            }

            let table = LocalTable::of(tone).unwrap().unwrap();

            assert!(table.rows == expected, "{temperature} {tint}");
        }
    }
}

#[cfg(test)]
mod run_tests {
    use super::*;
    use crate::develop::RawRecipe;
    use crate::develop::range::RangeMap;
    use crate::pixels::{PixelBuffer, PixelLayout};
    use pr_core::edit::blob_store::BlobShape;

    #[test]
    fn a_number_is_rounded_as_round_does_it() {
        let halves = (-600..=600).map(|half| f64::from(half) * 0.5);
        let near = halves.flat_map(|value| [value, value.next_down(), value.next_up()]);
        let odd = [0.0, -0.0, 4096.0, 1e9, -1e9, f64::MIN_POSITIVE, f64::NAN];
        for value in near.chain(odd) {
            assert_eq!(rounded(value), value.round() as i32, "{value:?}");
        }
    }

    #[test]
    fn a_run_weighs_as_its_positions_one_by_one() {
        let stroke = Stroke {
            radius: 20_000,
            hardness: 30,
            flow: 90,
            erase: false,
            points: vec![Point { x: 10_000, y: 20_000 }, Point { x: 80_000, y: 70_000 }],
        };
        let shapes = [
            Shape::Brush {
                strokes: vec![Arc::new(stroke)],
            },
            Shape::Linear {
                from: Point { x: 0, y: 0 },
                to: Point { x: 90_000, y: 60_000 },
            },
        ];
        // Rows that stay, change and come back, as of a warped picture, and positions outside it.
        let x: Vec<f64> = (0..RUN_PIXELS).map(|at| at as f64 * 13.37 - 40.0).collect();
        let y: Vec<f64> = (0..RUN_PIXELS)
            .map(|at| 111.5 + ((at / 7) % 3) as f64 * 40.25)
            .collect();
        let mut weights: Vec<MaskWeight> = shapes
            .iter()
            .flat_map(|shape| [false, true].map(|invert| MaskWeight::of(shape, invert, 700, 400).unwrap()))
            .collect();
        // The other two rasters: a brush that is being painted on, and a mask picture.
        let mut raster = BrushRaster::new(700, 400).unwrap();
        let Shape::Brush { strokes } = &shapes[0] else {
            unreachable!()
        };
        raster.update(strokes);
        let picture = Blob {
            kind: BlobKind::Mask,
            shape: BlobShape {
                width: 7,
                height: 5,
                source_width: 700,
                source_height: 400,
            },
            pixels: (0..35u8).map(|at| at * 7).collect(),
        };
        for area in [
            WeightArea::Painting(Box::new(raster)),
            WeightArea::of_picture(Some(&Arc::new(picture)), 700, 400),
        ] {
            let area = Arc::new(area);
            weights.extend([false, true].map(|invert| MaskWeight {
                area: Arc::clone(&area),
                invert,
                range: None,
            }));
        }
        // And the first of them narrowed by a range.
        let mut photo = PixelBuffer::allocate(70, 40, PixelLayout::Bgr32).unwrap();
        for (at, byte) in photo.bytes_mut().unwrap().iter_mut().enumerate() {
            *byte = (at % 251) as u8;
        }
        let range = Range {
            invert: true,
            kind: RangeKind::Luma {
                from: 20,
                to: 60,
                soft_from: 10,
                soft_to: 10,
            },
        };
        let plane = RangeMap::of(&photo, &RawRecipe::default())
            .unwrap()
            .plane(&range.kind)
            .unwrap();
        let mut narrowed = weights[0].clone();
        narrowed.range = Some(PlacedRange::of(&range, Arc::new(plane), (700, 400)));
        weights.push(narrowed);

        for (mask, weight) in weights.iter().enumerate() {
            let mut run = [0.0; RUN_PIXELS];
            weight.run(&x, &y, &mut run);
            let single: Vec<f64> = x.iter().zip(&y).map(|(&x, &y)| weight.at(x, y)).collect();
            assert!(single.iter().any(|&value| value > 0.0), "mask {mask} weighs nothing");
            assert_eq!(run.to_vec(), single, "mask {mask}");
        }
    }
}

#[cfg(test)]
mod cover_tests {
    use super::*;

    /// The covering as it was before strips and `hypot`-free pixels: every distance by [`Segment::distance`], on one
    /// thread, down to boxes of 4 pixels a side.
    fn cover_before(raster: &mut BrushRaster, area: PixelBox, segments: &[Segment], tip: Tip) {
        let (columns, rows) = (area.right - area.left, area.bottom - area.top);
        let x = (area.left + area.right) as f64 / 2.0;
        let y = (area.top + area.bottom) as f64 / 2.0;
        let reach = ((columns - 1) as f64 / 2.0).hypot((rows - 1) as f64 / 2.0) + 1e-6;
        let distances: Vec<f64> = segments.iter().map(|segment| segment.distance(x, y)).collect();
        let nearest = distances.iter().copied().fold(f64::INFINITY, f64::min);
        if nearest - reach >= tip.radius {
            return;
        }
        if tip.is_full_at(nearest + reach) {
            let full = tip.value(0.0);
            for row in area.rows(raster.width) {
                for pixel in &mut raster.top[row] {
                    *pixel = (*pixel).max(full);
                }
            }
            return;
        }
        let limit = (nearest + 2.0 * reach).min(tip.radius + reach);
        let near: Vec<Segment> = segments
            .iter()
            .zip(&distances)
            .filter(|&(_, &distance)| distance <= limit)
            .map(|(&segment, _)| segment)
            .collect();
        if columns <= 4 && rows <= 4 {
            for row in area.top..area.bottom {
                for column in area.left..area.right {
                    let (x, y) = (column as f64 + 0.5, row as f64 + 0.5);
                    let distance = near
                        .iter()
                        .map(|segment| segment.distance(x, y))
                        .fold(f64::INFINITY, f64::min);
                    let pixel = &mut raster.top[row * raster.width + column];
                    *pixel = (*pixel).max(tip.value(distance));
                }
            }
            return;
        }
        let middle_column = area.left + columns.div_ceil(2);
        let middle_row = area.top + rows.div_ceil(2);
        for (top, bottom) in [(area.top, middle_row), (middle_row, area.bottom)] {
            for (left, right) in [(area.left, middle_column), (middle_column, area.right)] {
                let part = PixelBox {
                    left,
                    top,
                    right,
                    bottom,
                };
                if !part.is_empty() {
                    cover_before(raster, part, &near, tip);
                }
            }
        }
    }

    fn assert_as_before((width, height): (i32, i32), segments: &[Segment], tip: Tip, what: &str) {
        let mut before = BrushRaster::new(width, height).unwrap();
        let mut now = before.clone();
        let area = segments.iter().fold(PixelBox::default(), |area, segment| {
            area.joined(now.reach_of(segment, tip.radius))
        });
        if area.is_empty() {
            return;
        }
        cover_before(&mut before, area, segments, tip);
        now.cover(area, segments, tip);
        let differs = before.top.iter().zip(&now.top).position(|(a, b)| a != b);
        assert_eq!(differs, None, "{what}: {tip:?} {segments:?}");
    }

    #[test]
    fn a_stroke_covers_the_bytes_it_covered_before() {
        let mut seed = 7_u64;
        let mut below = move |limit: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % limit
        };
        for case in 0..400 {
            let size = [(2048, 1365), (600, 400), (700, 1000), (900, 12)][case % 4];
            // Some positions outside the raster, some on a half pixel, some anywhere.
            let shift = [0.0, 0.5, 0.013_7][below(3) as usize];
            let spread = [1, 8, 100, 900][below(4) as usize];
            let middle = (below(size.0 as u64) as f64, below(size.1.min(1365) as u64) as f64);
            let mut point = || {
                let mut side = |middle: f64| middle + below(2 * spread + 1) as f64 - spread as f64 + shift;
                (side(middle.0), side(middle.1))
            };
            let mut segments = Vec::new();
            for at in 0..1 + case % 23 {
                let from = point();
                // Points among the pieces.
                let to = if at % 5 == 4 { from } else { point() };
                segments.push(Segment { from, to });
            }
            let large = below(4) == 0;
            let radius = 0.5 + below(if large { 500 } else { 60 }) as f64 * [1.0, 0.77][below(2) as usize];
            let hardness = [0, 1, 50, 99, 100, below(101)][below(6) as usize] as f64 / 100.0;
            let flow = [1, 10, 30, 50, 90, 100, 1 + below(100)][below(7) as usize] as f64 / 100.0;
            let tip = Tip { radius, hardness, flow };
            assert_as_before(size, &segments, tip, &format!("case {case}"));
        }
    }

    #[test]
    fn a_pixel_exactly_on_an_edge_or_between_two_levels_is_as_before() {
        // Pixel centres lie exactly 10 and 5 pixels from these, also aslant (6 and 8, 3 and 4).
        let dot = Segment {
            from: (100.5, 100.5),
            to: (100.5, 100.5),
        };
        let aslant = Segment {
            from: (40.5, 40.5),
            to: (70.5, 80.5),
        };
        // A flow of 10 makes 25.5 levels, one of 50 makes 127.5; half a soft fall halves them again.
        for segment in [dot, aslant] {
            for radius in [5.0, 10.0, 20.0] {
                for hardness in [0.0, 0.5, 1.0] {
                    for flow in [0.1, 0.5, 1.0] {
                        let tip = Tip { radius, hardness, flow };
                        assert_as_before((512, 512), &[segment], tip, "edge");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod noise_key_tests {
    use super::*;

    fn key(last: Point, noise: i32, invert: bool) -> u64 {
        let stroke = Stroke {
            radius: 4_000,
            hardness: 50,
            flow: 100,
            erase: false,
            points: vec![Point { x: 10_000, y: 10_000 }, last],
        };
        let mask = Mask {
            on: true,
            invert,
            shape: Shape::Brush {
                strokes: vec![Arc::new(stroke)],
            },
            range: None,
            tone: MaskTone {
                noise,
                ..MaskTone::default()
            },
        };
        MaskStage::new(&[Arc::new(mask)], 200, 100).unwrap().noise_key()
    }

    #[test]
    fn the_key_follows_what_decides_the_noise_reduction() {
        let point = Point { x: 60_000, y: 40_000 };
        let first = key(point, 30, false);

        assert_eq!(first, key(point, 30, false), "equal masks of other allocations");
        assert_ne!(first, 0);
        assert_ne!(first, key(Point { x: 60_001, ..point }, 30, false), "a point");
        assert_ne!(first, key(point, 31, false), "the amount");
        assert_ne!(first, key(point, 30, true), "the inversion");
        assert_eq!(key(point, 0, false), 0, "no mask asks for noise reduction");
    }
}
