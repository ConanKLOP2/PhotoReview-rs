//! Removed objects (Rust-only: no C# counterpart): the stored patch of each [`Removal`] drawn over the upright 8-bit
//! base, before the spots and every other stage. Only pixels inside the rectangle of a patch change, and of those only
//! where its alpha is above 0.
//!
//! A patch is BGRA with straight alpha. Where its alpha is 0 it holds the picture as it was when the patch was made.
//! When the sensor values of the look differ from those of the removal, that ring gives one gain per channel, in linear
//! light, for the colours of the patch.

use std::sync::Arc;

use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind};
use pr_core::edit::local::{LOCAL_FEATHER_MAX, LOCALS_SCALE, Point, Removal, Spot};
use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::raw_base::{decode, encode};
use super::render::{LookError, for_each_band};
use super::{Look, RawRecipe};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Widest gain the ring can ask for, and its inverse the narrowest: the whole range of the RAW exposure.
const GAIN_LIMIT: f64 = 64.0;

/// One table per channel that takes a colour of a patch to the sensor values of the look.
type Tables = [[u8; 256]; 3];

/// What the patch of one removal puts into the picture.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PatchKey {
    patch: BlobKey,
    area: (Point, Point),
    opacity: i32,
    feather: i32,
    made_for: RawRecipe,
}

/// What the healed picture of a look is made of besides its source: looks with an equal value have the same one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Healing {
    spots: Vec<Spot>,
    removals: Vec<PatchKey>,
    /// The sensor values of the look; only with removals, whose colours depend on them.
    raw: RawRecipe,
}

impl Healing {
    pub(super) fn of(look: &Look) -> Self {
        let removals: Vec<PatchKey> = look
            .removals()
            .iter()
            .filter(|removal| patch_of(removal).is_some())
            .map(|removal| PatchKey {
                patch: removal.patch,
                area: removal.area,
                opacity: removal.opacity,
                feather: removal.feather,
                made_for: removal.raw,
            })
            .collect();
        let raw = if removals.is_empty() {
            RawRecipe::default()
        } else {
            look.raw.clamped()
        };
        Self {
            spots: look.spots().to_vec(),
            removals,
            raw,
        }
    }

    /// The spots to apply to the picture of `old` to get the one of `self`: the same removals and sensor values, and
    /// the spots of `old` come first. Empty when the two are equal; `None` when only the source can give it.
    pub fn tail_of(&self, old: &Self) -> Option<&[Spot]> {
        if self.removals != old.removals || self.raw != old.raw {
            return None;
        }
        self.spots.strip_prefix(old.spots.as_slice())
    }

    pub(super) fn spots(&self) -> &[Spot] {
        &self.spots
    }

    /// How many spots `self` and `other` start with alike; `None` when their removals or sensor values differ.
    pub(super) fn common_spots(&self, other: &Self) -> Option<usize> {
        (self.removals == other.removals && self.raw == other.raw).then(|| {
            self.spots
                .iter()
                .zip(&other.spots)
                .take_while(|(one, two)| one == two)
                .count()
        })
    }

    /// `self` with only its first `count` spots.
    pub(super) fn first_spots(&self, count: usize) -> Self {
        Self {
            spots: self.spots.iter().take(count).copied().collect(),
            removals: self.removals.clone(),
            raw: self.raw,
        }
    }

    /// The source is the healed picture.
    pub fn is_empty(&self) -> bool {
        self.spots.is_empty() && self.removals.is_empty()
    }
}

/// The patch `removal` draws: none when it is off, or without pixels that fit their shape. The store loads every patch
/// or gives no content at all.
fn patch_of(removal: &Removal) -> Option<&Blob> {
    let blob = removal.pixels.as_deref().filter(|_| removal.on)?;
    let length = usize::try_from(blob.shape.width)
        .ok()?
        .checked_mul(usize::try_from(blob.shape.height).ok()?)?
        .checked_mul(PIXEL)?;
    (blob.kind == BlobKind::Patch && length > 0 && blob.pixels.len() == length).then_some(blob)
}

/// Draws the patches of `removals` over `image`, in order, for a look with the sensor values `raw` (clamped). After an
/// `Err` the image may hold only a part of them, so the caller drops it.
pub(super) fn apply_removals(
    image: &mut PixelBuffer,
    removals: &[Arc<Removal>],
    raw: RawRecipe,
    cancel: &CancelToken,
) -> Result<(), LookError> {
    for removal in removals {
        if cancel.is_canceled() {
            break;
        }
        if let Some(blob) = patch_of(removal) {
            draw(image, removal, blob, raw, cancel)?;
        }
    }
    if cancel.is_canceled() {
        return Err(LookError::Canceled);
    }
    Ok(())
}

/// Where a patch lies, in pixels of the picture; it may reach past it.
#[derive(Debug, Clone, Copy)]
struct Placed {
    left: i64,
    top: i64,
    width: i64,
    height: i64,
}

impl Placed {
    fn of(area: (Point, Point), width: i64, height: i64) -> Self {
        let scale = i64::from(LOCALS_SCALE);
        // To the nearest pixel edge. The values are `i32` and the sides are, so the products fit an `i64`.
        let edge = |value: i32, side: i64| (2 * i64::from(value) * side + scale).div_euclid(2 * scale);
        let (from, to) = area;
        let (left, top) = (edge(from.x, width), edge(from.y, height));
        Self {
            left,
            top,
            width: edge(to.x, width) - left,
            height: edge(to.y, height) - top,
        }
    }
}

/// A patch ready to be sampled.
struct Patch<'a> {
    pixels: &'a [u8],
    /// The alpha of `pixels`, feathered.
    alpha: &'a [u8],
    width: usize,
    height: usize,
    tables: Option<&'a Tables>,
}

impl Patch<'_> {
    /// The colour and the alpha (`0..=1`) at `(u, v)`, in pixels of the patch, between the four pixels around it. Each
    /// colour counts by its alpha, so a pixel without alpha gives none. `None` where there is no alpha at all.
    fn sample(&self, u: f64, v: f64) -> Option<([f32; 3], f32)> {
        let (left, right, across) = neighbours(u, self.width);
        let (top, bottom, down) = neighbours(v, self.height);
        let mut alpha = 0.0_f32;
        let mut colour = [0.0_f32; 3];
        for (row, row_weight) in [(top, 1.0 - down), (bottom, down)] {
            for (column, column_weight) in [(left, 1.0 - across), (right, across)] {
                let at = row * self.width + column;
                let weight = column_weight * row_weight * f32::from(self.alpha[at]);
                if weight <= 0.0 {
                    continue;
                }
                alpha += weight;
                for (channel, sum) in colour.iter_mut().enumerate() {
                    let value = self.pixels[at * PIXEL + channel];
                    let value = self.tables.map_or(value, |tables| tables[channel][usize::from(value)]);
                    *sum += weight * f32::from(value);
                }
            }
        }
        (alpha > 0.0).then(|| (colour.map(|sum| sum / alpha), alpha / 255.0))
    }
}

/// The two pixels of a row of `length` around `position`, and the share of the second.
fn neighbours(position: f64, length: usize) -> (usize, usize, f32) {
    let last = length.saturating_sub(1);
    let position = position.clamp(0.0, last as f64);
    // Not negative and at most `last`.
    let first = position as usize;
    (first, (first + 1).min(last), (position - first as f64) as f32)
}

fn draw(
    image: &mut PixelBuffer,
    removal: &Removal,
    blob: &Blob,
    raw: RawRecipe,
    cancel: &CancelToken,
) -> Result<(), LookError> {
    let (width, height) = (i64::from(image.width()), i64::from(image.height()));
    let placed = Placed::of(removal.area, width, height);
    let (first_x, end_x) = (placed.left.max(0), (placed.left + placed.width).min(width));
    let (first_y, end_y) = (placed.top.max(0), (placed.top + placed.height).min(height));
    if first_x >= end_x || first_y >= end_y {
        return Ok(());
    }
    // `patch_of` checked that both sides and their product fit.
    let across = usize::try_from(blob.shape.width).unwrap_or(0);
    let down = usize::try_from(blob.shape.height).unwrap_or(0);
    // A side of the patch on the border of the picture has nothing to fade into.
    let inner = [
        placed.left > 0,
        placed.top > 0,
        placed.left + placed.width < width,
        placed.top + placed.height < height,
    ];
    let alpha = feathered(&blob.pixels, across, down, removal.feather, inner)?;
    let stride = usize::try_from(image.stride()).unwrap_or(0);
    let tables = if removal.raw.clamped() == raw {
        None
    } else {
        Some(gain_tables(image.bytes()?, stride, (width, height), placed, blob))
    };
    let patch = Patch {
        pixels: &blob.pixels,
        alpha: &alpha,
        width: across,
        height: down,
        tables: tables.as_ref(),
    };
    let premultiplied = image.layout() == PixelLayout::Pbgra32;
    let opacity = removal.opacity.clamp(1, 100) as f32 / 100.0;
    let step_x = across as f64 / placed.width as f64;
    let step_y = down as f64 / placed.height as f64;
    // Inside the picture, so none of these is negative.
    let index = |value: i64| usize::try_from(value).unwrap_or(0);
    let bytes = image.bytes_mut()?;
    let Some(rows) = bytes.get_mut(index(first_y) * stride..index(end_y) * stride) else {
        return Ok(());
    };
    let pixels = (end_x - first_x) * (end_y - first_y);
    for_each_band(rows, stride, pixels, cancel, |first_row, band| {
        // `chunks_exact_mut(0)` panics.
        if stride == 0 {
            return;
        }
        for (row, line) in (first_row..).zip(band.chunks_exact_mut(stride)) {
            if cancel.is_canceled() {
                return;
            }
            let y = first_y + row as i64;
            let v = ((y - placed.top) as f64 + 0.5) * step_y - 0.5;
            let columns = &mut line[index(first_x) * PIXEL..index(end_x) * PIXEL];
            for (x, pixel) in (first_x..).zip(columns.chunks_exact_mut(PIXEL)) {
                let u = ((x - placed.left) as f64 + 0.5) * step_x - 0.5;
                let Some((colour, alpha)) = patch.sample(u, v) else {
                    continue;
                };
                let amount = alpha * opacity;
                let most = if premultiplied { pixel[3] } else { u8::MAX };
                for (to, value) in pixel.iter_mut().zip(colour) {
                    let from = f32::from(*to);
                    // Between two values of `0..=255`.
                    *to = ((from + amount * (value - from)).round() as u8).min(most);
                }
            }
        }
    });
    Ok(())
}

/// The alpha of the `width` x `height` BGRA `pixels`, faded in over `feather` percent of half the shorter side, counted
/// from the nearest pixel without alpha. `inner` says which of the sides left, top, right and bottom have picture beyond
/// them: there the outside counts as without alpha.
fn feathered(pixels: &[u8], width: usize, height: usize, feather: i32, inner: [bool; 4]) -> Result<Vec<u8>, LookError> {
    let length = width * height;
    let out_of_memory = |byte_count: usize| {
        LookError::Pixels(PixelBufferError::OutOfMemory {
            byte_count: i64::try_from(byte_count).unwrap_or(i64::MAX),
        })
    };
    let mut alpha: Vec<u8> = Vec::new();
    alpha.try_reserve_exact(length).map_err(|_| out_of_memory(length))?;
    alpha.extend(pixels.chunks_exact(PIXEL).map(|pixel| pixel[3]));
    let feather = usize::try_from(feather.clamp(0, LOCAL_FEATHER_MAX)).unwrap_or(0);
    if feather == 0 {
        return Ok(alpha);
    }
    let ramp = (feather * width.min(height) + 100) / 200 + 1;
    // Steps (8 neighbours) to the nearest pixel without alpha.
    let mut steps: Vec<u16> = Vec::new();
    steps.try_reserve_exact(length).map_err(|_| out_of_memory(2 * length))?;
    let [left, top, right, bottom] = inner;
    steps.extend(alpha.iter().enumerate().map(|(at, &value)| {
        let (x, y) = (at % width, at / width);
        let border = (left && x == 0) || (top && y == 0) || (right && x + 1 == width) || (bottom && y + 1 == height);
        match (value, border) {
            (0, _) => 0,
            (_, true) => 1,
            (_, false) => u16::MAX,
        }
    }));
    // From the top left, then the same from the bottom right.
    for backward in [false, true] {
        let at = |x: usize, y: usize| {
            let at = y * width + x;
            if backward { length - 1 - at } else { at }
        };
        for y in 0..height {
            for x in 0..width {
                let mut best = steps[at(x, y)];
                if x > 0 {
                    best = best.min(steps[at(x - 1, y)].saturating_add(1));
                }
                if y > 0 {
                    for above in x.saturating_sub(1)..(x + 2).min(width) {
                        best = best.min(steps[at(above, y - 1)].saturating_add(1));
                    }
                }
                steps[at(x, y)] = best;
            }
        }
    }
    for (value, &step) in alpha.iter_mut().zip(&steps) {
        let share = usize::from(step).min(ramp);
        // Not above the value itself.
        *value = ((usize::from(*value) * share + ramp / 2) / ramp) as u8;
    }
    Ok(alpha)
}

/// The tables of the gains that take the ring of `blob` (its pixels without alpha) to the pixels of the picture under it.
/// Clipped samples say nothing about the gain and are left out; a channel without a sample keeps its values.
fn gain_tables(picture: &[u8], stride: usize, size: (i64, i64), placed: Placed, blob: &Blob) -> Tables {
    let across = i64::from(blob.shape.width);
    let down = i64::from(blob.shape.height);
    let linear: [f64; 256] = std::array::from_fn(|value| decode(value as f64 / 255.0));
    let mut now = [0.0_f64; 3];
    let mut then = [0.0_f64; 3];
    let width = usize::try_from(across).unwrap_or(1).max(1);
    for (at, pixel) in blob.pixels.chunks_exact(PIXEL).enumerate() {
        if pixel[3] != 0 {
            continue;
        }
        // The picture pixel under the middle of this one.
        let (column, row) = ((at % width) as i64, (at / width) as i64);
        let x = placed.left + (2 * column + 1) * placed.width / (2 * across);
        let y = placed.top + (2 * row + 1) * placed.height / (2 * down);
        if x < 0 || y < 0 || x >= size.0 || y >= size.1 {
            continue;
        }
        let start = usize::try_from(y).unwrap_or(0) * stride + usize::try_from(x).unwrap_or(0) * PIXEL;
        let Some(under) = picture.get(start..start + PIXEL) else {
            continue;
        };
        // Three channels: the sums end the zip before the fourth byte.
        for ((now, then), (&under, &before)) in now.iter_mut().zip(&mut then).zip(under.iter().zip(pixel)) {
            if under < u8::MAX && before < u8::MAX {
                *now += linear[usize::from(under)];
                *then += linear[usize::from(before)];
            }
        }
    }
    std::array::from_fn(|channel| {
        let gain = if now[channel] > 0.0 && then[channel] > 0.0 {
            (now[channel] / then[channel]).clamp(1.0 / GAIN_LIMIT, GAIN_LIMIT)
        } else {
            1.0
        };
        // The value is in 0..=1, so the conversion cannot truncate.
        std::array::from_fn(|value| (encode((linear[value] * gain).min(1.0)) * 255.0).round() as u8)
    })
}
