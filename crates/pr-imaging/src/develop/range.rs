//! What a range mask takes from the photo (Rust-only: no C# counterpart): a small map of the colours of the upright
//! source, and from it one plane of weights per [`RangeKind`].
//!
//! Index `c` of a pixel is blue, green, red here, as in the pixel buffer. A stored colour is red, green, blue; only
//! reading a [`RangeKind`] and [`RangeMap::range_color_at`] turn the order round.
//!
//! **The map** is the source, or its integer means where the long side is above [`RANGE_MAP_SIDE`], blurred by
//! `[1, 2, 1] / 4` along both axes. Of a RAW developed from its sensor data, the exposure and white balance of that
//! development are then taken out again, so moving them does not move the selection except where data was clipped. Its
//! highlight recovery stays: that curve depends on the sensor data, which the renderer does not have.
//!
//! **The weight**, with `S(t) = t^2 (3 - 2t)` and `t` clamped to `0..=1`:
//!
//! - Luma: `Y = (0.2126 R + 0.7152 G + 0.0722 B) * 100 / 255` of the encoded bytes, `a = max(soft_from, 2)` and
//!   `b = max(soft_to, 2)`; `S((Y - (from - a)) / a) * (1 - S((Y - to) / b))`.
//! - Colour: in OKLab, `d = sqrt(da^2 + db^2 + (0.25 dL)^2)` and `r = 0.01 + 0.24 * tolerance / 100`;
//!   `1 - S((d - r / 2) / (r / 2))`, the largest over the colours, and 0 without one.

use std::collections::TryReserveError;
use std::sync::LazyLock;

use pr_core::edit::local::{RANGE_VALUE_MAX, RangeKind};
use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::RawRecipe;
use super::lut::{srgb_to_linear, white_balance_stops};
use super::raw_base::{Shoulder, decode, encode};
use super::render::{for_each_band, unpremultiply};

/// The longest long side of a [`RangeMap`].
pub const RANGE_MAP_SIDE: i32 = 2048;

/// Bytes of one pixel of a map.
const CHANNELS: usize = 3;

/// The linear light of every encoded sRGB byte.
static LINEAR: LazyLock<[f64; 256]> =
    LazyLock::new(|| std::array::from_fn(|value| srgb_to_linear(value as f64 / 255.0)));

/// The colours of one photo at a size of at most [`RANGE_MAP_SIDE`].
#[derive(Debug)]
pub struct RangeMap {
    width: usize,
    height: usize,
    /// Blue, green, red, row by row.
    bgr: Vec<u8>,
}

/// The weights of one [`RangeKind`] over a map, without the inversion of its range.
#[derive(Debug)]
pub struct RangePlane {
    size: (usize, usize),
    weights: Vec<u8>,
}

impl RangePlane {
    /// Width and height of the plane.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// The weights, `0..=255`, row by row.
    pub fn bytes(&self) -> &[u8] {
        &self.weights
    }
}

impl RangeMap {
    /// Of the upright `src`, which was developed from sensor data with `raw` when that is on.
    pub fn of(src: &PixelBuffer, raw: &RawRecipe) -> Result<Self, PixelBufferError> {
        let source = src.bytes()?;
        let layout = src.layout();
        let side = |value: i32| usize::try_from(value).unwrap_or(0).max(1);
        let (source_width, source_height) = (side(src.width()), side(src.height()));
        let stride = side(src.stride());
        let (width, height) = map_size(src.width(), src.height());
        let line = width * CHANNELS;
        let out_of_memory = |_: TryReserveError| PixelBufferError::OutOfMemory {
            byte_count: i64::try_from(line.saturating_mul(height)).unwrap_or(i64::MAX),
        };
        let mut bgr = zeroed(line * height).map_err(out_of_memory)?;
        // The work is in the source pixels.
        let pixels = i64::from(src.width()) * i64::from(src.height());
        let none = CancelToken::none();
        for_each_band(&mut bgr, line, pixels, &none, |first_row, band| {
            let mut sums = vec![[0u64; CHANNELS + 1]; width];
            for (y, row) in (first_row..).zip(band.chunks_exact_mut(line)) {
                // Not empty: the map is never taller or wider than the source.
                let (top, bottom) = (y * source_height / height, (y + 1) * source_height / height);
                sums.fill([0; CHANNELS + 1]);
                for from in source.chunks_exact(stride).skip(top).take(bottom - top) {
                    for (x, sum) in sums.iter_mut().enumerate() {
                        let (left, right) = (x * source_width / width, (x + 1) * source_width / width);
                        add(
                            layout,
                            &from[left * BYTES_PER_PIXEL as usize..right * BYTES_PER_PIXEL as usize],
                            sum,
                        );
                    }
                }
                for (to, &[blue, green, red, count]) in row.chunks_exact_mut(CHANNELS).zip(&sums) {
                    let count = count.max(1);
                    // The mean of bytes is a byte.
                    let mean = |total: u64| u8::try_from((total + count / 2) / count).unwrap_or(u8::MAX);
                    to.copy_from_slice(&[mean(blue), mean(green), mean(red)]);
                }
            }
        });
        blur(&mut bgr, width, height).map_err(out_of_memory)?;
        neutralise(&mut bgr, raw.clamped());
        Ok(Self { width, height, bgr })
    }

    /// Width and height of the map.
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The colour, red first, at the position `(x, y)` of a source of `width` x `height` pixels: what a colour range
    /// samples.
    pub fn range_color_at(&self, x: f64, y: f64, (width, height): (i32, i32)) -> [u8; 3] {
        let at = |position: f64, source: i32, map: usize| {
            let at = (position + 0.5) * map as f64 / f64::from(source.max(1));
            // Not negative and below `map` (a NaN becomes 0).
            at.clamp(0.0, (map - 1) as f64) as usize
        };
        let start = (at(y, height, self.height) * self.width + at(x, width, self.width)) * CHANNELS;
        [self.bgr[start + 2], self.bgr[start + 1], self.bgr[start]]
    }

    /// The weights of `kind` for every pixel of the map.
    pub fn plane(&self, kind: &RangeKind) -> Result<RangePlane, TryReserveError> {
        let weigher = Weigher::of(kind);
        let mut weights = zeroed(self.width * self.height)?;
        let pixels = i64::try_from(weights.len()).unwrap_or(i64::MAX);
        for_each_band(
            &mut weights,
            self.width,
            pixels,
            &CancelToken::none(),
            |first_row, band| {
                let from = &self.bgr[first_row * self.width * CHANNELS..];
                for (weight, pixel) in band.iter_mut().zip(from.chunks_exact(CHANNELS)) {
                    // The weight is in `0..=1`.
                    *weight = (weigher.at([pixel[0], pixel[1], pixel[2]]) * 255.0).round() as u8;
                }
            },
        );
        Ok(RangePlane {
            size: self.size(),
            weights,
        })
    }
}

/// The weight, `0..=1`, of `kind` for the colour `bgr`, without the inversion of its range.
pub fn range_weight(kind: &RangeKind, bgr: [u8; 3]) -> f64 {
    Weigher::of(kind).at(bgr)
}

/// A [`RangeKind`] made ready for many colours.
enum Weigher {
    Luma {
        from: f64,
        to: f64,
        below: f64,
        above: f64,
    },
    Color {
        /// In OKLab.
        colors: Vec<[f64; 3]>,
        /// Half the radius.
        half: f64,
    },
}

impl Weigher {
    fn of(kind: &RangeKind) -> Self {
        let value = |value: i32| f64::from(value.clamp(0, RANGE_VALUE_MAX));
        match kind {
            RangeKind::Luma {
                from,
                to,
                soft_from,
                soft_to,
            } => Self::Luma {
                from: value(*from),
                to: value(*to),
                below: value(*soft_from).max(2.0),
                above: value(*soft_to).max(2.0),
            },
            RangeKind::Color { tolerance, colors } => Self::Color {
                colors: colors
                    .iter()
                    .map(|&[red, green, blue]| oklab([blue, green, red]))
                    .collect(),
                half: (0.01 + 0.24 * value(*tolerance) / 100.0) / 2.0,
            },
        }
    }

    fn at(&self, bgr: [u8; 3]) -> f64 {
        match self {
            Self::Luma { from, to, below, above } => {
                let [blue, green, red] = bgr.map(f64::from);
                let y = (0.2126 * red + 0.7152 * green + 0.0722 * blue) * 100.0 / 255.0;
                smooth((y - (from - below)) / below) * (1.0 - smooth((y - to) / above))
            }
            Self::Color { colors, half } => {
                let [light, a, b] = oklab(bgr);
                colors.iter().fold(0.0, |best, &[to_light, to_a, to_b]| {
                    let (light, a, b) = (0.25 * (light - to_light), a - to_a, b - to_b);
                    let distance = (a * a + b * b + light * light).sqrt();
                    f64::max(best, 1.0 - smooth((distance - half) / half))
                })
            }
        }
    }
}

fn smooth(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `L`, `a`, `b` of OKLab, the published formulas.
pub(super) fn oklab([blue, green, red]: [u8; 3]) -> [f64; 3] {
    let [r, g, b] = [red, green, blue].map(|value| LINEAR[usize::from(value)]);
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785_0 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205_0 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766_0 * s,
    ]
}

/// The size of the map of a `width` x `height` source.
fn map_size(width: i32, height: i32) -> (usize, usize) {
    let (width, height) = (width.max(1), height.max(1));
    let long = width.max(height);
    let target = long.min(RANGE_MAP_SIDE);
    let scaled = |side: i32| {
        let rounded = (i64::from(side) * i64::from(target) + i64::from(long) / 2) / i64::from(long);
        // At most `target`, as `side` is at most `long`.
        usize::try_from(rounded.max(1)).unwrap_or(1)
    };
    (scaled(width), scaled(height))
}

fn zeroed(length: usize) -> Result<Vec<u8>, TryReserveError> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length)?;
    bytes.resize(length, 0);
    Ok(bytes)
}

/// Adds the colours of `pixels` to the sums of blue, green, red and their count; a fully transparent one has no colour.
fn add(layout: PixelLayout, pixels: &[u8], sum: &mut [u64; CHANNELS + 1]) {
    for pixel in pixels.chunks_exact(BYTES_PER_PIXEL as usize) {
        let mut colour = [pixel[0], pixel[1], pixel[2]];
        if layout == PixelLayout::Pbgra32 {
            match pixel[3] {
                0 => continue,
                u8::MAX => {}
                alpha => colour = colour.map(|value| unpremultiply(value, alpha)),
            }
        }
        for (total, value) in sum.iter_mut().zip(colour) {
            *total += u64::from(value);
        }
        sum[CHANNELS] += 1;
    }
}

/// `[1, 2, 1] / 4` along the rows, then along the columns; the edge pixels repeat.
fn blur(bgr: &mut [u8], width: usize, height: usize) -> Result<(), TryReserveError> {
    let line = width * CHANNELS;
    let mut across = zeroed(bgr.len())?;
    let pixels = i64::try_from(width.saturating_mul(height)).unwrap_or(i64::MAX);
    let none = CancelToken::none();
    let mean = |before: u8, at: u8, after: u8| {
        let sum = u16::from(before) + 2 * u16::from(at) + u16::from(after);
        u8::try_from((sum + 2) / 4).unwrap_or(u8::MAX)
    };
    let source: &[u8] = bgr;
    for_each_band(&mut across, line, pixels, &none, |first_row, band| {
        for (y, row) in (first_row..).zip(band.chunks_exact_mut(line)) {
            let from = &source[y * line..(y + 1) * line];
            for (index, to) in row.iter_mut().enumerate() {
                let before = if index < CHANNELS { index } else { index - CHANNELS };
                let after = if index + CHANNELS < line {
                    index + CHANNELS
                } else {
                    index
                };
                *to = mean(from[before], from[index], from[after]);
            }
        }
    });
    for_each_band(bgr, line, pixels, &none, |first_row, band| {
        for (y, row) in (first_row..).zip(band.chunks_exact_mut(line)) {
            let at = |y: usize| &across[y * line..(y + 1) * line];
            let (before, here, after) = (at(y.saturating_sub(1)), at(y), at((y + 1).min(height - 1)));
            for (index, to) in row.iter_mut().enumerate() {
                *to = mean(before[index], here[index], after[index]);
            }
        }
    });
    Ok(())
}

/// Takes the exposure and white balance of the development from sensor data out of the map, in linear light.
fn neutralise(bgr: &mut [u8], raw: RawRecipe) {
    if !raw.is_on() {
        return;
    }
    let exposure = f64::from(raw.exposure) / 100.0;
    // The gain lies under the shoulder of a camera match, which stays in the map.
    let shoulder = Shoulder::of_recipe(&raw);
    let tables = white_balance_stops(raw.temperature, raw.tint).map(|stop| {
        let gain = (exposure + stop).exp2();
        std::array::from_fn::<u8, 256, _>(|value| {
            let shaped = value as f64 / 255.0;
            let linear = decode(shoulder.map_or(shaped, |shoulder| shoulder.remove(shaped))) / gain;
            let neutral = shoulder.map_or_else(
                || encode(linear.min(1.0)),
                |shoulder| shoulder.apply(encode(linear)).min(1.0),
            );
            // In `0..=1`.
            (neutral * 255.0).round() as u8
        })
    });
    for pixel in bgr.chunks_exact_mut(CHANNELS) {
        for (value, table) in pixel.iter_mut().zip(&tables) {
            *value = table[usize::from(*value)];
        }
    }
}
