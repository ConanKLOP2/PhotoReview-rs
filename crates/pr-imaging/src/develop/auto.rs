//! Automatic light, colour and white balance from the photo itself (Rust-only: no C# counterpart). Formulas only: no
//! model, nothing random, integers out in the units of the recipe.
//!
//! `base` is the picture the tone sliders are applied to, upright and unedited, at any size. [`auto_tone`] and
//! [`auto_balance`] look at a copy of at most [`SAMPLE_LONG_SIDE`] pixels on its long side, of which the crop and the
//! geometry of the look are kept; fully transparent pixels are left out. Nothing else of the look counts, so asking
//! again after the values were applied gives the same answer.
//!
//! For a photo developed from sensor data `base` is its neutral base ([`super::raw_base::make_base`]). That base is
//! 8 bit and clipped at display white: what the sensor holds above it is not seen here, so the exposure is limited as
//! for any other picture, and the values are those of the tone sliders, not of the sensor values. The white balance is
//! relative to the one of the camera.
//!
//! Measured on 64 real photos: the tone values suit photos that are not faded. For the white balance, of the estimators
//! tried against casts of 7 to 18 degrees that were put on the photos, grey edge was best (median angle left 3.6 to 4.3
//! degrees); sunsets measure 15 to 43 degrees towards red. A faded photo and fog both have a high black point, but only
//! the faded one has fine detail in most of the frame.
//!
//! Edges next to a clipped area are left out of the white balance: their colour is the complement of the cast. A sun or a
//! lamp that stays just below clipping is not recognised and can still decide the colour. The black and white sliders do
//! not reach far into the middle tones, so the black point of a photo lifted to 70..100 comes down to about 30..65 only.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelLayout};

use super::lut::{ToneLut, srgb_to_linear};
use super::neutral::{WhiteBalance, neutral_balance};
use super::proxy::shrink;
use super::render::{LookError, render_look_cancellable, unpremultiply};
use super::{DevelopTone, Look, RenderScale, ToneRecipe};

/// Long side of the copy that is measured: enough for shares and percentiles, and cheap to render many times.
pub const SAMPLE_LONG_SIDE: u32 = 512;

/// Linear light of a middle grey card: what the typical brightness of a photo is moved towards.
const MIDDLE: f64 = 0.18;
/// The part of the way to [`MIDDLE`] that is taken: a full correction makes every scene look alike.
const EXPOSURE_SHARE: f64 = 0.6;
/// Keeps the logarithm of black finite.
const LIGHT_FLOOR: f64 = 0.001;
/// Limits of the exposure in EV: beyond them noise or flatness shows.
const EXPOSURE_MIN_EV: f64 = -1.5;
const EXPOSURE_MAX_EV: f64 = 2.0;

/// Luma below which a pixel counts as near black, for the scene and for the shadows.
const DARK_LUMA: usize = 40;
/// Luma from which a pixel counts as a light or as very bright.
const LIGHT_LUMA: usize = 200;
/// A night picture is near black this much, with lights in this range of shares.
const NIGHT_DARK_SHARE: f64 = 0.6;
const NIGHT_LIGHTS_MIN: f64 = 0.001;
const NIGHT_LIGHTS_MAX: f64 = 0.15;
/// The part of a brightening a night picture gets.
const NIGHT_EXPOSURE_SHARE: f64 = 0.25;
/// Snow and high key: this share above this luma, with 5 to 95 % closer together than the spread, or with the median
/// this high (dark things in the snow widen the spread, not the meaning of the picture).
const HIGH_KEY_LUMA: usize = 170;
const HIGH_KEY_SHARE: f64 = 0.6;
const HIGH_KEY_SPREAD: i32 = 90;
const HIGH_KEY_MEDIAN: i32 = 200;
/// The part of a darkening a high key picture gets.
const HIGH_KEY_EXPOSURE_SHARE: f64 = 0.25;
/// A white ground or sky is neither darkened nor flattened to grey. It is measured as the level that the lightest fifth
/// of the pixels reaches, and fades in over the ramp below [`WHITE_GROUND_LUMA`]: off-white paper or studio grounds are
/// rarely at 255, and one level of them must not change the picture by a whole stop.
const WHITE_GROUND_PER_MILLE: usize = 800;
const WHITE_GROUND_LUMA: i32 = 240;
const WHITE_GROUND_RAMP: i32 = 10;
/// Haze: the points closer than [`FOG_SPREAD`] with even the darkest this light. A dim picture is not haze.
const HAZE_DARKEST: i32 = 64;
/// What haze gets of the exposure, the most contrast and the most whites and blacks: it should still look like haze.
const HAZE_EXPOSURE_SHARE: f64 = 0.25;
const HAZE_CONTRAST_MAX: f64 = 10.0;
const HAZE_POINTS_MOST: i32 = 20;

/// The most of the pixels that the values may push to white, in per mille.
const CLIP_PER_MILLE: usize = 5;
/// An input level from which a pixel counts as white already.
const CLIPPED_INPUT: u8 = 254;

/// Highlights go down from this share of lights, fully at this much above it.
const HIGHLIGHTS_FROM: f64 = 0.20;
const HIGHLIGHTS_OVER: f64 = 0.40;
const HIGHLIGHTS_MOST: f64 = 80.0;
/// The part of the highlight reduction a high key picture gets.
const HIGH_KEY_HIGHLIGHTS_SHARE: f64 = 0.25;
/// Shadows go up from this share of near black, fully at this much above it.
const SHADOWS_FROM: f64 = 0.20;
const SHADOWS_OVER: f64 = 0.40;
const SHADOWS_MOST: f64 = 60.0;
/// The part of the shadow lift a night picture gets.
const NIGHT_SHADOWS_SHARE: f64 = 0.4;

/// The usual distance between the quartiles of luma, and how far from it nothing is done.
const USUAL_QUARTILES: i32 = 90;
const QUARTILES_SLACK: i32 = 15;
/// Contrast for a spread that would have to double.
const CONTRAST_GAIN: f64 = 40.0;
const CONTRAST_MIN: f64 = -15.0;
const CONTRAST_MAX: f64 = 25.0;

/// Per mille of the pixels below the white point and below the black point.
const WHITE_PER_MILLE: usize = 997;
const BLACK_PER_MILLE: usize = 3;
/// The levels these two points are brought to, and how near counts as there.
const WHITE_TARGET: i32 = 250;
const BLACK_TARGET: i32 = 5;
const POINT_SLACK: i32 = 3;
/// Limit of whites and blacks: stronger values bend the curve visibly.
const POINTS_MOST: i32 = 40;
/// Below this distance of the two points the photo is fog or nearly one tone: only half the way.
const FOG_SPREAD: i32 = 120;
/// Below this distance there is one tone only, and nothing to adjust.
const FLAT_SPREAD: i32 = 4;

/// Mean chroma (`max - min` of a pixel, 1 is full) below which the photo is grey or black and white.
const GREY_CHROMA: f64 = 0.02;
/// Vibrance falls from its most at the first mean chroma to nothing at the second.
const PALE_CHROMA: f64 = 0.05;
const COLOURFUL_CHROMA: f64 = 0.25;
const VIBRANCE_MOST: f64 = 30.0;
/// Saturation is this part of the vibrance, so at most 5.
const VIBRANCE_PER_SATURATION: i32 = 6;

/// A faded photo has all tones lifted (a black point from [`HAZE_DARKEST`]), its black and white points closer than
/// [`FADED_SPREAD`] and, unlike fog, detail everywhere: in this share of the square cells of side [`DETAIL_CELL`], 10 to
/// 90 % of the lumas are further apart than [`DETAIL_SPREAD`].
/// A wider picture has its contrast; this limit is chosen, not measured.
const FADED_SPREAD: i32 = 160;
const DETAIL_CELL: usize = 16;
const DETAIL_SPREAD: usize = 10;
const DETAIL_PERCENT: usize = 60;
/// What a faded photo may get: more of the black and white points, towards a black point a little above the usual one.
const FADED_BLACK_TARGET: i32 = 12;
const FADED_BLACKS_MOST: i32 = 80;
const FADED_WHITES_MOST: i32 = 60;

/// Long side of the copy whose edges give the white balance.
const EDGE_LONG_SIDE: usize = 224;
/// Weights of the blur before the gradient reach this far: three times its sigma of 1.
const BLUR_REACH: usize = 3;
/// A sample with a channel of linear light from here up is clipped.
const EDGE_CLIPPED: f64 = 0.95;
/// The power of the mean of the gradients: it weighs the strong edges.
const EDGE_POWER: i32 = 6;
/// A pixel has an edge when the Sobel gradient of a channel, in linear light, is above this: more than rounding and
/// fine noise give. With fewer such pixels than [`EDGE_MIN_PIXELS`] a few spots would decide the colour of the light,
/// so there is no answer.
const EDGE_MIN: f64 = 0.02;
const EDGE_MIN_PIXELS: usize = 64;
/// The part of a cast that is taken away.
const CAST_SHARE: f64 = 0.8;
/// Angles between the estimate and grey, in degrees. Below the first there is nothing to do.
const CAST_NONE: f64 = 1.5;
/// Towards yellow or red the share falls from all at the first angle to half at the second, and above the third it is
/// the colour of the scene (a sunset), not a cast.
const WARM_FULL: f64 = 10.0;
const WARM_HALF: f64 = 18.0;
const WARM_MOST: f64 = 24.0;
/// Towards blue the whole share is taken up to this angle, and nothing above it.
const COOL_MOST: f64 = 24.0;
/// Limit of the temperature either way.
const TEMPERATURE_MOST: i32 = 80;
/// Limit of the tint either way. Light is seldom far off towards green or magenta: a larger estimate comes from the
/// scene (a pink dawn turned teal at 80).
const TINT_MOST: i32 = 30;

/// The values of one automatic adjustment, in the units of the recipe (exposure in hundredths of an EV).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AutoTone {
    pub exposure: i32,
    pub contrast: i32,
    pub highlights: i32,
    pub shadows: i32,
    pub whites: i32,
    pub blacks: i32,
    pub vibrance: i32,
    pub saturation: i32,
}

/// Light and colour for `base` as `look` crops and turns it. All values are 0 for a picture without an opaque pixel or
/// of one tone.
pub fn auto_tone(base: &PixelBuffer, look: &Look, cancel: &CancelToken) -> Result<AutoTone, LookError> {
    let sample = Sample::of(base, look, cancel)?;
    let none = AutoTone::default();
    if sample.pixels.is_empty() {
        return Ok(none);
    }
    let before = sample.levels(none);
    let dark = before.percentile(BLACK_PER_MILLE);
    let light = before.percentile(WHITE_PER_MILLE);
    if light - dark < FLAT_SPREAD {
        return Ok(none);
    }
    let night = before.share_below(DARK_LUMA) >= NIGHT_DARK_SHARE
        && (NIGHT_LIGHTS_MIN..=NIGHT_LIGHTS_MAX).contains(&before.share_from(LIGHT_LUMA));
    let high_key = before.share_from(HIGH_KEY_LUMA) >= HIGH_KEY_SHARE
        && (before.percentile(950) - before.percentile(50) < HIGH_KEY_SPREAD
            || before.percentile(500) >= HIGH_KEY_MEDIAN);
    let ground = before.percentile(WHITE_GROUND_PER_MILLE);
    // 1 below the ramp, 0 from the white ground level.
    let darkening = (f64::from(WHITE_GROUND_LUMA - ground) / f64::from(WHITE_GROUND_RAMP)).clamp(0.0, 1.0);
    // Within the slider limits and only made smaller, so the cast is exact.
    let soften = |value: i32| {
        if value < 0 {
            (f64::from(value) * darkening).round() as i32
        } else {
            value
        }
    };
    let faded = dark >= HAZE_DARKEST && light - dark < FADED_SPREAD && !high_key && sample.textured();
    let fog = !faded && light - dark < FOG_SPREAD;
    let haze = fog && dark >= HAZE_DARKEST;

    let mut tone = AutoTone {
        exposure: soften(sample.exposure(night, high_key, haze)),
        ..none
    };
    let exposed = sample.levels(tone);
    let part = |share: f64, from: f64, over: f64| ((share - from) / over).clamp(0.0, 1.0);
    // Within 0..=80 and 0..=60, so the casts are exact.
    let keep = if high_key { HIGH_KEY_HIGHLIGHTS_SHARE } else { 1.0 };
    tone.highlights =
        -((part(exposed.share_from(LIGHT_LUMA), HIGHLIGHTS_FROM, HIGHLIGHTS_OVER) * HIGHLIGHTS_MOST * keep).round()
            as i32);
    let lift = if night { NIGHT_SHADOWS_SHARE } else { 1.0 };
    tone.shadows =
        (part(exposed.share_below(DARK_LUMA), SHADOWS_FROM, SHADOWS_OVER) * SHADOWS_MOST * lift).round() as i32;
    check(cancel)?;

    // With the highlights already down, so that what they bring back does not limit the exposure.
    let allowed = sample.pixels.len() * CLIP_PER_MILLE / 1000;
    if tone.exposure > 0 {
        tone.exposure = first(0, tone.exposure, |exposure| {
            sample.new_clips(AutoTone {
                exposure: exposure + 1,
                ..tone
            }) > allowed
        });
    }
    check(cancel)?;

    let toned = sample.levels(tone);
    let quartiles = toned.percentile(750) - toned.percentile(250);
    // Night and high key pictures have their quartiles close together on purpose.
    if !night && !high_key && quartiles > 0 && (quartiles - USUAL_QUARTILES).abs() > QUARTILES_SLACK {
        let wanted = (f64::from(USUAL_QUARTILES) / f64::from(quartiles) - 1.0) * CONTRAST_GAIN;
        let most = if haze { HAZE_CONTRAST_MAX } else { CONTRAST_MAX };
        tone.contrast = wanted.clamp(CONTRAST_MIN, most).round() as i32;
    }
    tone.contrast = soften(tone.contrast);
    if tone.contrast > 0 {
        tone.contrast = first(0, tone.contrast, |contrast| {
            sample.new_clips(AutoTone {
                contrast: contrast + 1,
                ..tone
            }) > allowed
        });
    }
    check(cancel)?;

    let (whites_most, blacks_most, black_target) = if faded {
        (FADED_WHITES_MOST, FADED_BLACKS_MOST, FADED_BLACK_TARGET)
    } else if haze {
        (HAZE_POINTS_MOST, HAZE_POINTS_MOST, BLACK_TARGET)
    } else {
        (POINTS_MOST, POINTS_MOST, BLACK_TARGET)
    };
    sample.set_whites(&mut tone, fog, night, whites_most, allowed);
    check(cancel)?;
    let blacks_target = if fog {
        let at_rest = sample.levels(tone).percentile(BLACK_PER_MILLE);
        at_rest + (black_target - at_rest) / 2
    } else {
        black_target
    };
    sample.set_blacks(&mut tone, night, high_key, blacks_most, blacks_target);
    check(cancel)?;

    let chroma = sample.mean_chroma();
    if chroma >= GREY_CHROMA {
        let pale = ((COLOURFUL_CHROMA - chroma) / (COLOURFUL_CHROMA - PALE_CHROMA)).clamp(0.0, 1.0);
        tone.vibrance = (pale * VIBRANCE_MOST).round() as i32;
        tone.saturation = tone.vibrance / VIBRANCE_PER_SATURATION;
    }
    Ok(tone)
}

/// The white balance for `base` as `look` crops and turns it, from the colour of its edges (grey edge). `None` when
/// the picture has too few edges, or when their colour is too far from grey to be a cast. Zero values when there is
/// nothing to correct.
pub fn auto_balance(base: &PixelBuffer, look: &Look, cancel: &CancelToken) -> Result<Option<WhiteBalance>, LookError> {
    let sample = Sample::of(base, look, cancel)?;
    let colour = sample.edge_colour();
    check(cancel)?;
    Ok(colour.and_then(correction))
}

/// The sliders that take away the part of the cast `colour` (the light in linear values, blue first, each above 0).
fn correction(colour: [f64; 3]) -> Option<WhiteBalance> {
    let [blue, _, red] = colour;
    let length = colour.iter().map(|value| value * value).sum::<f64>().sqrt();
    let cosine = colour.iter().sum::<f64>() / (length * 3.0f64.sqrt());
    let angle = cosine.clamp(-1.0, 1.0).acos().to_degrees();
    let warm = red > blue;
    if angle > if warm { WARM_MOST } else { COOL_MOST } {
        return None;
    }
    if angle < CAST_NONE {
        return Some(WhiteBalance {
            temperature: 0,
            tint: 0,
        });
    }
    let share = if warm {
        1.0 - ((angle - WARM_FULL) / (WARM_HALF - WARM_FULL)).clamp(0.0, 1.0) / 2.0
    } else {
        1.0
    };
    // The sliders are linear in the logarithms of the ratios, so the power takes that part of the unclamped values.
    let found = neutral_balance(colour.map(|value| value.powf(CAST_SHARE * share)));
    Some(WhiteBalance {
        temperature: found.temperature.clamp(-TEMPERATURE_MOST, TEMPERATURE_MOST),
        tint: found.tint.clamp(-TINT_MOST, TINT_MOST),
    })
}

/// One pass of a Gaussian blur of sigma 1 over the rows (`along_x`) or the columns of `plane`, `width` pixels a row.
/// What lies outside or has no colour is left out of the weights.
fn blur(plane: &[Option<[f64; 3]>], width: usize, along_x: bool) -> Vec<Option<[f64; 3]>> {
    let weights: [f64; 2 * BLUR_REACH + 1] = std::array::from_fn(|index| {
        let away = index as f64 - BLUR_REACH as f64;
        (-away * away / 2.0).exp()
    });
    let height = plane.len() / width.max(1);
    plane
        .iter()
        .enumerate()
        .map(|(at, centre)| -> Option<[f64; 3]> {
            centre.as_ref()?;
            let (x, y) = (at % width, at / width);
            let (place, length, step) = if along_x { (x, width, 1) } else { (y, height, width) };
            let mut sum = [0.0f64; 3];
            let mut total = 0.0;
            for (offset, weight) in (0..).zip(weights) {
                let Some(from) = (place + offset).checked_sub(BLUR_REACH).filter(|&from| from < length) else {
                    continue;
                };
                let Some(value) = plane[at - place * step + from * step] else {
                    continue;
                };
                for (sum, value) in sum.iter_mut().zip(value) {
                    *sum += value * weight;
                }
                total += weight;
            }
            // The centre is in the sum, so `total` is above 0.
            Some(sum.map(|sum| sum / total))
        })
        .collect()
}

/// `marked`, rows of `width`, with every pixel of the square of `reach` around a marked one marked too.
fn grown(marked: &[bool], width: usize, reach: usize) -> Vec<bool> {
    let mut grown = vec![false; marked.len()];
    let height = marked.len() / width.max(1);
    for (at, _) in marked.iter().enumerate().filter(|&(_, &marked)| marked) {
        let (x, y) = (at % width, at / width);
        for line in y.saturating_sub(reach)..(y + reach + 1).min(height) {
            grown[line * width + x.saturating_sub(reach)..line * width + (x + reach + 1).min(width)].fill(true);
        }
    }
    grown
}

fn check(cancel: &CancelToken) -> Result<(), LookError> {
    if cancel.is_canceled() {
        Err(LookError::Canceled)
    } else {
        Ok(())
    }
}

/// The smallest value of `low..=high` that `reached` accepts, `high` when none below it does. `reached` rises.
fn first(mut low: i32, mut high: i32, reached: impl Fn(i32) -> bool) -> i32 {
    while low < high {
        let middle = low + (high - low) / 2;
        if reached(middle) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

/// The linear light of each 8-bit sRGB level.
fn linear_levels() -> [f64; 256] {
    let mut levels = [0.0; 256];
    for (slot, value) in levels.iter_mut().zip(0..=u8::MAX) {
        *slot = srgb_to_linear(f64::from(value) / 255.0);
    }
    levels
}

/// The brightness of a pixel, blue first, as the colour stage weighs it.
fn luma([blue, green, red]: [u8; 3]) -> usize {
    (54 * usize::from(red) + 183 * usize::from(green) + 19 * usize::from(blue) + 128) >> 8
}

/// The smallest and the largest channel.
fn extremes([blue, green, red]: [u8; 3]) -> (u8, u8) {
    (blue.min(green).min(red), blue.max(green).max(red))
}

/// How many pixels have each luma.
struct Levels {
    counts: [usize; 256],
    total: usize,
}

impl Levels {
    /// The smallest luma that at least `per_mille` of the pixels do not exceed.
    fn percentile(&self, per_mille: usize) -> i32 {
        let rank = (self.total * per_mille).div_ceil(1000).max(1);
        let mut seen = 0;
        for (level, count) in (0..).zip(self.counts) {
            seen += count;
            if seen >= rank {
                return level;
            }
        }
        i32::from(u8::MAX)
    }

    fn share_below(&self, level: usize) -> f64 {
        self.counts.iter().take(level).sum::<usize>() as f64 / self.total.max(1) as f64
    }

    fn share_from(&self, level: usize) -> f64 {
        self.counts.iter().skip(level).sum::<usize>() as f64 / self.total.max(1) as f64
    }
}

/// The reduced, cropped and turned base: blue, green, red, not premultiplied.
struct Sample {
    /// The opaque pixels.
    pixels: Vec<[u8; 3]>,
    /// All pixels row by row, `None` for a fully transparent one.
    picture: Vec<Option<[u8; 3]>>,
    width: usize,
}

impl Sample {
    fn of(base: &PixelBuffer, look: &Look, cancel: &CancelToken) -> Result<Self, LookError> {
        check(cancel)?;
        let long = base.width().max(base.height()).unsigned_abs();
        let factor = long.div_ceil(SAMPLE_LONG_SIDE).max(1);
        let side = |length: i32| i64::from(length.unsigned_abs().div_ceil(factor));
        // This many pixels make `shrink` reduce by exactly `factor`.
        let reduced = shrink(base, side(base.width()) * side(base.height()))?;
        let reduced = reduced.as_ref().unwrap_or(base);
        let frame = Look {
            geometry: look.geometry,
            crop: look.crop,
            ..Look::default()
        };
        let shown = render_look_cancellable(reduced, &frame, RenderScale::FULL, cancel)?;
        let shown = shown.as_ref().unwrap_or(reduced);
        let width = usize::try_from(shown.width()).unwrap_or(0);
        let mut pixels = Vec::new();
        let mut picture = Vec::new();
        for y in 0..shown.height() {
            for pixel in shown.get_row(y)?.chunks_exact(BYTES_PER_PIXEL as usize) {
                let bgr = [pixel[0], pixel[1], pixel[2]];
                let alpha = match shown.layout() {
                    PixelLayout::Bgr32 => u8::MAX,
                    PixelLayout::Pbgra32 => pixel[3],
                };
                let colour = match alpha {
                    0 => None,
                    u8::MAX => Some(bgr),
                    _ => Some(bgr.map(|value| unpremultiply(value, alpha))),
                };
                pixels.extend(colour);
                picture.push(colour);
            }
        }
        Ok(Self { pixels, picture, width })
    }

    /// Whether fine detail is in most of the picture: see [`DETAIL_CELL`]. Only cells that are whole and opaque count.
    fn textured(&self) -> bool {
        if self.width == 0 {
            return false;
        }
        let height = self.picture.len() / self.width;
        let (mut cells, mut detailed) = (0usize, 0usize);
        for top in (0..height / DETAIL_CELL).map(|row| row * DETAIL_CELL) {
            for left in (0..self.width / DETAIL_CELL).map(|column| column * DETAIL_CELL) {
                let mut lumas = [0usize; DETAIL_CELL * DETAIL_CELL];
                let mut filled = 0;
                for line in self.picture.chunks_exact(self.width).skip(top).take(DETAIL_CELL) {
                    for &pixel in line[left..left + DETAIL_CELL].iter().flatten() {
                        lumas[filled] = luma(pixel);
                        filled += 1;
                    }
                }
                if filled < lumas.len() {
                    continue;
                }
                lumas.sort_unstable();
                cells += 1;
                if lumas[filled * 9 / 10] - lumas[filled / 10] > DETAIL_SPREAD {
                    detailed += 1;
                }
            }
        }
        cells > 0 && detailed * 100 >= cells * DETAIL_PERCENT
    }

    /// The picture in linear light, its long side at most [`EDGE_LONG_SIDE`], with its width: each pixel the mean of
    /// the opaque ones it covers. The second list tells which of them cover a clipped sample.
    fn linear_copy(&self) -> (Vec<Option<[f64; 3]>>, Vec<bool>, usize) {
        let light = linear_levels();
        let width = self.width;
        let height = self.picture.len() / width.max(1);
        let long = width.max(height);
        let side = |length: usize| {
            if long <= EDGE_LONG_SIDE {
                length
            } else {
                ((length * EDGE_LONG_SIDE + long / 2) / long).max(1)
            }
        };
        let (columns, rows) = (side(width), side(height));
        let mut copy = Vec::with_capacity(columns * rows);
        let mut clipped = Vec::with_capacity(columns * rows);
        for row in 0..rows {
            for column in 0..columns {
                let mut sum = [0.0f64; 3];
                let mut count = 0u32;
                let mut high = false;
                for y in row * height / rows..(row + 1) * height / rows {
                    let from = y * width + column * width / columns;
                    let to = y * width + (column + 1) * width / columns;
                    for pixel in self.picture[from..to].iter().flatten() {
                        for (total, &value) in sum.iter_mut().zip(pixel) {
                            let value = light[usize::from(value)];
                            high |= value >= EDGE_CLIPPED;
                            *total += value;
                        }
                        count += 1;
                    }
                }
                copy.push((count > 0).then(|| sum.map(|total| total / f64::from(count))));
                clipped.push(high);
            }
        }
        (copy, clipped, columns)
    }

    /// The colour of the light by grey edge, blue first, with a geometric mean of 1: per channel the power mean of the
    /// gradient sizes. `None` when too few pixels have an edge, or a channel has none at all.
    fn edge_colour(&self) -> Option<[f64; 3]> {
        let (copy, clipped, width) = self.linear_copy();
        if width == 0 {
            return None;
        }
        let smooth = blur(&blur(&copy, width, true), width, false);
        let height = smooth.len() / width;
        // The blur and the gradient carry a clipped value this far.
        let spoiled = grown(&clipped, width, BLUR_REACH + 1);
        let mut sum = [0.0f64; 3];
        let mut edges = 0usize;
        for y in 1..height.saturating_sub(1) {
            for x in 1..width.saturating_sub(1) {
                let mut near = [[0.0f64; 3]; 9];
                let mut whole = true;
                for (place, slot) in near.iter_mut().enumerate() {
                    match smooth[(y - 1 + place / 3) * width + x - 1 + place % 3] {
                        Some(value) => *slot = value,
                        None => whole = false,
                    }
                }
                if !whole || spoiled[y * width + x] {
                    continue;
                }
                let gradient: [f64; 3] = std::array::from_fn(|channel| {
                    let at = |place: usize| near[place][channel];
                    let along_x = at(2) + 2.0 * at(5) + at(8) - at(0) - 2.0 * at(3) - at(6);
                    let along_y = at(6) + 2.0 * at(7) + at(8) - at(0) - 2.0 * at(1) - at(2);
                    along_x.hypot(along_y)
                });
                if gradient.iter().any(|&size| size > EDGE_MIN) {
                    edges += 1;
                }
                for (total, size) in sum.iter_mut().zip(gradient) {
                    *total += size.powi(EDGE_POWER);
                }
            }
        }
        if edges < EDGE_MIN_PIXELS || sum.iter().any(|&total| total <= 0.0) {
            return None;
        }
        let colour = sum.map(|total| total.powf(1.0 / f64::from(EDGE_POWER)));
        let mean = colour.iter().product::<f64>().cbrt();
        Some(colour.map(|value| value / mean))
    }

    /// The tables of the values of `tone` that act on one channel: what the renderer paints with.
    fn table(tone: AutoTone) -> ToneLut {
        ToneLut::from_look(
            &ToneRecipe {
                exposure: tone.exposure,
                contrast: tone.contrast,
                ..ToneRecipe::default()
            },
            &DevelopTone {
                highlights: tone.highlights,
                shadows: tone.shadows,
                whites: tone.whites,
                blacks: tone.blacks,
                ..DevelopTone::default()
            },
        )
    }

    /// The luma of the pixels after `tone`.
    fn levels(&self, tone: AutoTone) -> Levels {
        let table = Self::table(tone);
        let mut counts = [0usize; 256];
        for &[blue, green, red] in &self.pixels {
            let toned = [
                table.blue[usize::from(blue)],
                table.green[usize::from(green)],
                table.red[usize::from(red)],
            ];
            // The weights sum to 256, so a luma is at most 255.
            counts[luma(toned)] += 1;
        }
        Levels {
            counts,
            total: self.pixels.len(),
        }
    }

    /// The pixels that are not white and get a white channel by `tone`.
    fn new_clips(&self, tone: AutoTone) -> usize {
        let table = Self::table(tone);
        self.pixels
            .iter()
            .filter(|&&pixel| {
                let [blue, green, red] = pixel;
                extremes(pixel).1 < CLIPPED_INPUT
                    && (table.blue[usize::from(blue)] == u8::MAX
                        || table.green[usize::from(green)] == u8::MAX
                        || table.red[usize::from(red)] == u8::MAX)
            })
            .count()
    }

    /// Step 1: part of the way from the typical brightness to [`MIDDLE`], in hundredths of an EV.
    fn exposure(&self, night: bool, high_key: bool, haze: bool) -> i32 {
        let light = linear_levels();
        let mut values: Vec<f64> = self
            .pixels
            .iter()
            .map(|&pixel| {
                let [blue, green, red] = pixel.map(|value| light[usize::from(value)]);
                0.2126 * red + 0.7152 * green + 0.0722 * blue
            })
            .collect();
        let logs: f64 = values.iter().map(|value| value.max(LIGHT_FLOOR).log2()).sum();
        let log_average = logs / values.len() as f64;
        let middle = values.len() / 2;
        let (_, median, _) = values.select_nth_unstable_by(middle, f64::total_cmp);
        let typical = (log_average + median.max(LIGHT_FLOOR).log2()) / 2.0;
        let mut ev = (MIDDLE.log2() - typical) * EXPOSURE_SHARE;
        if night && ev > 0.0 {
            ev *= NIGHT_EXPOSURE_SHARE;
        }
        if haze {
            ev *= HAZE_EXPOSURE_SHARE;
        } else if high_key && ev < 0.0 {
            ev *= HIGH_KEY_EXPOSURE_SHARE;
        }
        // Within -150..=200, so the cast is exact.
        (ev.clamp(EXPOSURE_MIN_EV, EXPOSURE_MAX_EV) * 100.0).round() as i32
    }

    /// Step 2: the whites that bring the white point to its level, without pushing too much to white. The lights of a
    /// night picture are not pulled down.
    fn set_whites(&self, tone: &mut AutoTone, fog: bool, night: bool, most: i32, allowed: usize) {
        let start = *tone;
        let point = |whites: i32| self.levels(AutoTone { whites, ..start }).percentile(WHITE_PER_MILLE);
        let at_rest = point(0);
        let target = if fog {
            at_rest + (WHITE_TARGET - at_rest) / 2
        } else {
            WHITE_TARGET
        };
        if at_rest < target - POINT_SLACK {
            let whites = first(0, most, |whites| point(whites) >= target);
            tone.whites = first(0, whites, |whites| {
                self.new_clips(AutoTone {
                    whites: whites + 1,
                    ..start
                }) > allowed
            });
        } else if at_rest > target + POINT_SLACK && !night {
            tone.whites = first(-most, 0, |whites| point(whites + 1) > target);
        }
    }

    /// Step 2: the blacks that bring the black point to `target`. A night picture is not lifted, and the darkest
    /// tones of a high key picture are not pulled down.
    fn set_blacks(&self, tone: &mut AutoTone, night: bool, high_key: bool, most: i32, target: i32) {
        let start = *tone;
        let point = |blacks: i32| self.levels(AutoTone { blacks, ..start }).percentile(BLACK_PER_MILLE);
        let at_rest = point(0);
        if at_rest > target + POINT_SLACK && !high_key {
            tone.blacks = first(-most, 0, |blacks| point(blacks + 1) > target);
        } else if at_rest < target - POINT_SLACK && !night {
            tone.blacks = first(0, most, |blacks| point(blacks) >= target);
        }
    }

    fn mean_chroma(&self) -> f64 {
        let spread: u64 = self
            .pixels
            .iter()
            .map(|&pixel| {
                let (low, high) = extremes(pixel);
                u64::from(high - low)
            })
            .sum();
        spread as f64 / (self.pixels.len().max(1) as f64 * 255.0)
    }
}
