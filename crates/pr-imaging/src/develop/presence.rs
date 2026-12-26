//! Local contrast, "clarity" (Rust-only: no C# counterpart). A pixel moves away from the base [`Analysis`] gives for its
//! place, or towards it: `delta = k * w * (Y - (a * Y + b))`, with `w = 4 Y (1 - Y)` sparing black and white and
//! `k = 1.2 s` for a positive strength `s` in -1..1, `0.8 s` for a negative one. The same `delta` goes to all three
//! channels.
//!
//! [`Clarity::correction`] gives it unrounded; as a [`LocalStage`] a [`Clarity`] adds it in the wide range, which is how
//! [`super::render`] draws a look, and [`apply_clarity`] adds it to an 8-bit picture.
//!
//! Surface detail ([`Texture`]) does the same with the band `D` of [`TextureBand`], as a share of white:
//! `delta = k * w * D / (1 + |D| / 0.08)`, `k = 1.5 s` for a positive strength, `s` for a negative one. Its `delta` and
//! that of clarity are both taken from the pixel as it was before haze removal. Masks add to the strength of both by
//! place ([`Clarity::with_masks`], [`Texture::with_masks`]).
//!
//! Haze removal ([`Dehaze`]) changes each channel `I` towards or away from the air light `A` of [`Haze`], with the
//! transmission `t`. For a positive strength `s`, `J = A + (I - A) / max(1 - s (1 - t), 0.2)`; for a negative one the
//! pixel is mixed towards `A` by `|s| (0.3 + 0.3 (1 - t))`. It works on encoded values, not on linear light.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelLayout};

use super::SLIDER_LIMIT;
use super::analysis::{Analysis, AnalysisError, Haze, PlaneRun, TextureBand, luma, pixel_luma};
use super::mask::{DetailValue, MaskStage};
use super::render::{for_each_band, premultiply, unpremultiply};
use super::wide::{LocalStage, RUN_PIXELS, WIDE_WHITE, WideRun, to_wide, wide_of};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// One strength of local contrast over one analysed picture.
#[derive(Debug, Clone, Copy)]
pub struct Clarity<'a> {
    analysis: &'a Analysis,
    /// The global slider, inside `-100..=100`.
    value: i32,
    /// Of `value`.
    gain: f32,
    /// Masks that add to `value` by place.
    masks: Option<&'a MaskStage>,
}

/// The factor of the correction at the strength `value` of `-100..=100`.
fn clarity_gain(value: i32) -> f32 {
    let strength = value as f32 / SLIDER_LIMIT as f32;
    let factor = if value > 0 { 1.2 } else { 0.8 };
    factor * strength
}

/// The `gain_of` the global `value` plus what `masks` add to `detail`, at each position of a run of `out.len()` pixels.
fn masked_gains(
    masks: &MaskStage,
    detail: DetailValue,
    value: i32,
    gain_of: fn(i32) -> f32,
    (x, y): (&[f64], &[f64]),
    out: &mut [f32],
) {
    let count = out.len();
    // The positions rounded as the single pixel rounds them.
    let narrowed = |from: &[f64]| {
        let mut to = [0.0; RUN_PIXELS];
        for (to, &from) in to.iter_mut().zip(from) {
            *to = f64::from(from as f32);
        }
        to
    };
    let (x, y) = (narrowed(x), narrowed(y));
    let mut amounts = [0; RUN_PIXELS];
    masks.amounts(
        detail,
        value,
        (&x[..count], &y[..count]),
        (-SLIDER_LIMIT, SLIDER_LIMIT),
        &mut amounts[..count],
    );
    for (out, &amount) in out.iter_mut().zip(&amounts) {
        *out = gain_of(amount);
    }
}

impl<'a> Clarity<'a> {
    /// `value` is the slider, clamped to `-100..=100`. `None` at 0: nothing changes.
    pub fn new(analysis: &'a Analysis, value: i32) -> Option<Self> {
        let value = value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        (value != 0).then(|| Self {
            analysis,
            value,
            gain: clarity_gain(value),
            masks: None,
        })
    }

    /// [`Clarity::new`] with what `masks` add by place; `None` when it is 0 and no mask asks for local contrast.
    pub fn with_masks(analysis: &'a Analysis, value: i32, masks: &'a MaskStage) -> Option<Self> {
        if !masks.asks(DetailValue::Clarity) {
            return Self::new(analysis, value);
        }
        let value = value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        Some(Self {
            analysis,
            value,
            gain: clarity_gain(value),
            masks: Some(masks),
        })
    }

    /// What to add, in 8-bit levels, to each channel of the pixel at `(x, y)` of the analysed picture (`(0.0, 0.0)` is its
    /// first pixel, also for a picture that is cropped or turned afterwards) whose [`super::analysis::luma`] is `luma`.
    pub fn correction(&self, x: f32, y: f32, luma: u8) -> f32 {
        let gain = self.masks.map_or(self.gain, |masks| {
            let range = (-SLIDER_LIMIT, SLIDER_LIMIT);
            let (x, y) = (f64::from(x), f64::from(y));
            clarity_gain(masks.amount_at(DetailValue::Clarity, self.value, x, y, range))
        });
        Self::correction_from(gain, self.analysis.coefficients(x, y), f32::from(luma))
    }

    /// The gain of each pixel of a run, as [`Clarity::correction`] takes it.
    fn gains(&self, x: &[f64], y: &[f64], out: &mut [f32]) {
        let Some(masks) = self.masks else {
            out.fill(self.gain);
            return;
        };
        masked_gains(masks, DetailValue::Clarity, self.value, clarity_gain, (x, y), out);
    }

    /// The correction of a pixel of luma `level` where the base is `a * level + b`.
    #[inline]
    fn correction_from(gain: f32, [a, b]: [f32; 2], level: f32) -> f32 {
        let unit = level / 255.0;
        gain * 4.0 * unit * (1.0 - unit) * (level - (a * level + b))
    }
}

impl LocalStage for Clarity<'_> {
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3] {
        add_detail(Some(*self), None, x, y, bgr, bgr)
    }
}

/// One strength of surface detail over the band of one picture.
#[derive(Debug, Clone, Copy)]
pub struct Texture<'a> {
    band: &'a TextureBand,
    /// The global slider, inside `-100..=100`.
    value: i32,
    /// Of `value`.
    gain: f32,
    /// Masks that add to `value` by place.
    masks: Option<&'a MaskStage>,
}

/// The factor of the correction at the strength `value` of `-100..=100`.
fn texture_gain(value: i32) -> f32 {
    let strength = value as f32 / SLIDER_LIMIT as f32;
    let factor = if value > 0 { 1.5 } else { 1.0 };
    factor * strength
}

impl<'a> Texture<'a> {
    /// `value` is the slider, clamped to `-100..=100`. `None` at 0: nothing changes.
    pub fn new(band: &'a TextureBand, value: i32) -> Option<Self> {
        let value = value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        (value != 0).then(|| Self {
            band,
            value,
            gain: texture_gain(value),
            masks: None,
        })
    }

    /// [`Texture::new`] with what `masks` add by place; `None` when it is 0 and no mask asks for surface detail.
    pub fn with_masks(band: &'a TextureBand, value: i32, masks: &'a MaskStage) -> Option<Self> {
        if !masks.asks(DetailValue::Texture) {
            return Self::new(band, value);
        }
        let value = value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        Some(Self {
            band,
            value,
            gain: texture_gain(value),
            masks: Some(masks),
        })
    }

    /// As [`Clarity::correction`].
    pub fn correction(&self, x: f32, y: f32, luma: u8) -> f32 {
        let gain = self.masks.map_or(self.gain, |masks| {
            let range = (-SLIDER_LIMIT, SLIDER_LIMIT);
            let (x, y) = (f64::from(x), f64::from(y));
            texture_gain(masks.amount_at(DetailValue::Texture, self.value, x, y, range))
        });
        Self::correction_from(gain, self.band.level(x, y), f32::from(luma))
    }

    /// The gain of each pixel of a run, as [`Texture::correction`] takes it.
    fn gains(&self, x: &[f64], y: &[f64], out: &mut [f32]) {
        let Some(masks) = self.masks else {
            out.fill(self.gain);
            return;
        };
        masked_gains(masks, DetailValue::Texture, self.value, texture_gain, (x, y), out);
    }

    /// The correction of a pixel of luma `level` where the band is `detail`, in levels.
    #[inline]
    fn correction_from(gain: f32, detail: f32, level: f32) -> f32 {
        let detail = detail / 255.0;
        // Strong edges are left alone more than fine structure.
        let held = detail / (1.0 + detail.abs() / 0.08);
        let unit = level / 255.0;
        gain * 4.0 * unit * (1.0 - unit) * held * 255.0
    }
}

/// The 8-bit luma of a pixel whose values come from [`wide_of`], so that the division gives them back.
fn source_luma(bgr: [u16; 3]) -> u8 {
    let level = wide_of(1);
    let [blue, green, red] = bgr.map(|value| u8::try_from(value / level).unwrap_or(u8::MAX));
    luma(blue, green, red)
}

/// `onto` with what clarity and texture find at the pixel whose unchanged wide values are `source`.
pub(super) fn add_detail(
    clarity: Option<Clarity<'_>>,
    texture: Option<Texture<'_>>,
    x: f64,
    y: f64,
    source: [u16; 3],
    onto: [u16; 3],
) -> [u16; 3] {
    let (x, y) = (x as f32, y as f32);
    let luma = source_luma(source);
    let levels = clarity.map_or(0.0, |clarity| clarity.correction(x, y, luma))
        + texture.map_or(0.0, |texture| texture.correction(x, y, luma));
    let delta = levels * f32::from(wide_of(1));
    onto.map(|value| to_wide(f32::from(value) + delta))
}

/// Haze removal, then clarity and texture, over a run of pixels: the values of [`Dehaze::apply`] and [`add_detail`].
pub(super) fn apply_run(
    haze: Option<Dehaze<'_>>,
    clarity: Option<Clarity<'_>>,
    texture: Option<Texture<'_>>,
    x: &[f64],
    y: &[f64],
    bgr: &mut WideRun,
) {
    if haze.is_none() && clarity.is_none() && texture.is_none() {
        return;
    }
    let count = x.len();
    let run = PlaneRun::of(x, y);
    // Of the pixels as they are before haze removal.
    let mut lumas = [0.0; RUN_PIXELS];
    let lumas = &mut lumas[..count];
    let [blue, green, red] = &*bgr;
    for (((to, &blue), &green), &red) in lumas.iter_mut().zip(blue).zip(green).zip(red) {
        *to = f32::from(source_luma([blue, green, red]));
    }
    if let Some(dehaze) = haze {
        dehaze.apply_run(&run, lumas, bgr);
    }
    if clarity.is_none() && texture.is_none() {
        return;
    }
    let mut levels = [0.0; RUN_PIXELS];
    let levels = &mut levels[..count];
    if let Some(clarity) = clarity {
        let mut base = [[0.0; 2]; RUN_PIXELS];
        clarity.analysis.coefficient_run(&run, &mut base);
        let mut gains = [0.0; RUN_PIXELS];
        clarity.gains(x, y, &mut gains[..count]);
        for (((to, &luma), &base), &gain) in levels.iter_mut().zip(&*lumas).zip(&base).zip(&gains) {
            *to = Clarity::correction_from(gain, base, luma);
        }
    }
    if let Some(texture) = texture {
        let mut band = [0.0; RUN_PIXELS];
        texture.band.level_run(&run, &mut band);
        let mut gains = [0.0; RUN_PIXELS];
        texture.gains(x, y, &mut gains[..count]);
        for (((to, &luma), &band), &gain) in levels.iter_mut().zip(&*lumas).zip(&band).zip(&gains) {
            *to += Texture::correction_from(gain, band, luma);
        }
    }
    for channel in bgr {
        for (value, &levels) in channel.iter_mut().zip(&*levels) {
            *value = to_wide(f32::from(*value) + levels * f32::from(wide_of(1)));
        }
    }
}

/// One strength of haze removal over one analysed picture.
#[derive(Debug, Clone, Copy)]
pub struct Dehaze<'a> {
    haze: &'a Haze,
    /// `-1..=1`, not 0.
    strength: f32,
}

impl<'a> Dehaze<'a> {
    /// `value` is the slider, clamped to `-100..=100`. `None` at 0: nothing changes.
    pub fn new(haze: &'a Haze, value: i32) -> Option<Self> {
        let value = value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        (value != 0).then(|| Self {
            haze,
            strength: value as f32 / SLIDER_LIMIT as f32,
        })
    }

    /// The air light in wide values.
    fn air(&self) -> [f32; 3] {
        self.haze.air().map(|air| air * f32::from(WIDE_WHITE))
    }

    /// What the transmission `through` does to all three channels: the divisor of the distance from the air light, or, for
    /// a negative strength, the share of haze to add.
    #[inline]
    fn effect(&self, through: f32) -> f32 {
        if self.strength > 0.0 {
            (1.0 - self.strength * (1.0 - through)).max(0.2)
        } else {
            0.3 + 0.3 * (1.0 - through)
        }
    }

    #[inline]
    fn changed(&self, value: u16, air: f32, effect: f32) -> u16 {
        let value = f32::from(value);
        to_wide(if self.strength > 0.0 {
            air + (value - air) / effect
        } else {
            value + (air - value) * -self.strength * effect
        })
    }

    /// Over the pixels of `run`, whose lumas are `lumas`.
    fn apply_run(&self, run: &PlaneRun, lumas: &[f32], bgr: &mut WideRun) {
        let mut effects = [0.0; RUN_PIXELS];
        let effects = &mut effects[..lumas.len()];
        self.haze.transmission_run(run, lumas, effects);
        for effect in effects.iter_mut() {
            *effect = self.effect(*effect);
        }
        for (channel, air) in bgr.iter_mut().zip(self.air()) {
            for (value, &effect) in channel.iter_mut().zip(&*effects) {
                *value = self.changed(*value, air, effect);
            }
        }
    }
}

impl LocalStage for Dehaze<'_> {
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3] {
        let through = self.haze.transmission(x as f32, y as f32, source_luma(bgr));
        let effect = self.effect(through);
        let mut out = bgr;
        for (out, air) in out.iter_mut().zip(self.air()) {
            *out = self.changed(*out, air, effect);
        }
        out
    }
}

/// A new picture with clarity `value` added to `src`, rounded once and clamped, or `None` at 0. `analysis` must be that
/// of `src`. The colour of a `Pbgra32` pixel is changed un-premultiplied; a fully transparent one is copied.
pub fn apply_clarity(
    src: &PixelBuffer,
    analysis: &Analysis,
    value: i32,
    cancel: &CancelToken,
) -> Result<Option<PixelBuffer>, AnalysisError> {
    let Some(clarity) = Clarity::new(analysis, value) else {
        return Ok(None);
    };
    let source = src.bytes().map_err(|_| AnalysisError::Disposed)?;
    let layout = src.layout();
    // The only failure left for the size of an existing picture is memory.
    let mut dst = PixelBuffer::allocate(src.width(), src.height(), layout).map_err(|_| AnalysisError::Memory)?;
    let stride = usize::try_from(dst.stride()).unwrap_or(0);
    let pixels = i64::from(src.width()) * i64::from(src.height());
    let target = dst.bytes_mut().map_err(|_| AnalysisError::Disposed)?;
    for_each_band(target, stride, pixels, cancel, |first_row, band| {
        // `chunks_exact(0)` panics.
        if stride == 0 {
            return;
        }
        let from = source.get(first_row.saturating_mul(stride)..).unwrap_or(&[]);
        let rows = from.chunks_exact(stride).zip(band.chunks_exact_mut(stride));
        for (row, (from, to)) in rows.enumerate() {
            let y = (first_row + row) as f32;
            let pairs = from.chunks_exact(PIXEL).zip(to.chunks_exact_mut(PIXEL));
            for (x, (from, to)) in pairs.enumerate() {
                let delta = clarity.correction(x as f32, y, pixel_luma(layout, from));
                shift_pixel(layout, from, to, delta);
            }
        }
    });
    if cancel.is_canceled() {
        return Err(AnalysisError::Canceled);
    }
    Ok(Some(dst))
}

fn shift_pixel(layout: PixelLayout, from: &[u8], to: &mut [u8], delta: f32) {
    let shift = |colour: u8| (f32::from(colour) + delta).round().clamp(0.0, 255.0) as u8;
    let alpha = from[3];
    to.copy_from_slice(from);
    match (layout, alpha) {
        (PixelLayout::Bgr32, _) | (PixelLayout::Pbgra32, 255) => {
            for colour in &mut to[..3] {
                *colour = shift(*colour);
            }
        }
        (PixelLayout::Pbgra32, 0) => {}
        (PixelLayout::Pbgra32, _) => {
            for colour in &mut to[..3] {
                *colour = premultiply(shift(unpremultiply(*colour, alpha)), alpha);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pr_core::edit::local::{Mask, MaskTone, Point, Shape};

    use super::*;

    #[test]
    fn masked_surface_detail_of_a_run_is_that_of_single_pixels() {
        let mut src = PixelBuffer::allocate(512, 8, PixelLayout::Bgr32).expect("allocate");
        for (index, to) in src.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            let value = if index % 4 < 2 { 108 } else { 148 };
            to.copy_from_slice(&[value, value, value, 255]);
        }
        let band = TextureBand::of(&src, &CancelToken::none()).expect("band");
        // A gradient across the picture, so that the weight differs from pixel to pixel.
        let mask = Arc::new(Mask {
            on: true,
            invert: false,
            shape: Shape::Linear {
                from: Point { x: 0, y: 0 },
                to: Point { x: 100_000, y: 0 },
            },
            range: None,
            tone: MaskTone {
                texture: -90,
                ..MaskTone::default()
            },
        });
        let masks = MaskStage::new(&[mask], 512, 8).expect("masks");
        let texture = Texture::with_masks(&band, 30, &masks).expect("a stage");
        let source = [wide_of(120), wide_of(130), wide_of(140)];
        // Between whole pixels, where the narrowing of a position counts.
        let x: [f64; RUN_PIXELS] = std::array::from_fn(|at| 3.3 + 7.7 * at as f64);
        let y = [2.6; RUN_PIXELS];
        let mut run: WideRun = source.map(|value| [value; RUN_PIXELS]);

        apply_run(None, None, Some(texture), &x, &y, &mut run);

        for (at, (&x, &y)) in x.iter().zip(&y).enumerate() {
            let single = add_detail(None, Some(texture), x, y, source, source);
            assert_eq!(run.map(|channel| channel[at]), single, "{at}");
        }
        assert!(run[0].iter().any(|&value| value != source[0]));
    }
}
