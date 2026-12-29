//! Applies a [`Look`] to a [`PixelBuffer`] (Rust-only, `docs/LIGHTROOM-PLAN.md` E2 and E7). Pure: a borrowed or shared
//! source is never changed; only [`render_look_owned`] may paint over a picture that nothing else holds. The crop is
//! taken from the upright image and copied or painted in the same pass, so at most one new buffer is made; a straightened
//! or turned picture is painted run by run as it is shaped, by the same threads.
//!
//! Every run that is painted comes with its position in the result and in the source ([`SourceRun`]). A detail stage needs
//! the neighbours of a pixel, so it runs over the finished buffer, and the vignette then follows it in one more pass.
//! Film grain is the last pass over the finished buffer.
//!
//! A mask with a range takes a map of the colours of the source ([`RangeMap`]) before noise reduction and before
//! anything is painted.
//!
//! The patches of the removed objects and then the spots of the look ([`apply_spots`]) come before everything else:
//! every other stage sees a copy of the source with them applied ([`healed_base`]), which the plane cache keeps for the
//! screen. [`render_look_owned`] applies them in place when nothing else holds the picture.
//!
//! With a [`LocalStage`] a pixel goes through it and the [`WideLut`] of the global tone instead of the tone tables.
//!
//! Haze removal ([`Dehaze`]), then local contrast ([`Clarity`]) with surface detail ([`Texture`]), then the corner light
//! of the lens, then the masks of the look ([`MaskStage`]) are such a stage. Noise reduction moves in front of the
//! painting when there is one of them, so that they do not bring removed noise back or lift it. The planes of the first
//! three are analysed from the whole source after it and before the first pixel is written. Planes that cannot be made
//! and masks that cannot be placed give an error, never a picture without the effect. Surface detail is left out of a
//! source whose long side is below [`TEXTURE_MIN_LONG_SIDE`]. The saturation of the masks joins the global one in the
//! colour stage, pixel by pixel.
//!
//! The sharpness, noise, local contrast and surface detail of the masks join the global values in [`Clarity`],
//! [`Texture`] and the detail stage, by the place of each pixel; a mask that has only sharpness or noise does not move
//! noise reduction in front. Surface detail of the masks is left out of a small source as the global one is.
//!
//! Distortion and colour edges of the lens are part of the shaping, and a purple fringe is greyed on the finished
//! buffer, before the detail stage.
//!
//! `Bgr32`: the fourth byte is copied. `Pbgra32`: a pixel with alpha 0 or 255 is handled directly; any other alpha is
//! un-premultiplied, mapped through the tables and premultiplied again, so the colour never exceeds the alpha, which is copied.
//! Big images are split into bands of rows, which several threads take one after another.

use std::any::Any;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::edit::local::{Mask, MaskTone, RangeKind, Spot as StoredSpot};
use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::analysis::{Analysis, AnalysisError, Haze, PLANE_LONG_SIDE, TEXTURE_MIN_LONG_SIDE, TextureBand};
use super::calibrate::CalibrationTable;
use super::color::{ColorTable, apply_color};
use super::detail::DetailPlan;
use super::geometry::{Positions, SourceRun};
use super::grade::GradeTable;
use super::grain::GrainMap;
use super::lens::{Defringe, Falloff, Warp};
use super::lut::ToneLut;
use super::mask::{DetailValue, MaskStage};
use super::mix::MixTable;
use super::patch::apply_removals;
use super::plane_cache::{self, PlaneKey, RangePlanes, ReshapeKey};
use super::presence::{self, Clarity, Dehaze, Texture, add_detail};
use super::proxy::LIVE_PIXELS;
use super::range::RangeMap;
use super::spot::{Spot, apply_spots};
use super::vignette::VignetteMap;
use super::wide::{LocalStage, RUN_PIXELS, WideLut, WideRun, wide_of};
use super::{CropRecipe, CropRect, Detail, Geometry, Look, Presence, RawRecipe, RenderScale, ToneRecipe, geometry};

/// An image of at least this many pixels is split between threads.
pub const PARALLEL_MIN_PIXELS: i64 = 1 << 20;

/// Most threads used for one image.
pub const MAX_THREADS: usize = 16;

/// Bands per thread: a thread that is slowed down takes fewer of them.
const BANDS_PER_THREAD: usize = 4;

/// The largest texture band the plane cache keeps: that of a 67-megapixel photo. Making the band of a 45-megapixel photo
/// takes twice as long as drawing the photo with it.
const CACHED_BAND_BYTES: i64 = 128 << 20;

/// The size of the texture band of a picture.
fn band_bytes(width: i32, height: i32) -> i64 {
    2 * i64::from(width) * i64::from(height)
}

/// The plane cache may hold a texture band of `band_bytes`.
fn keeps_band(band_bytes: i64) -> bool {
    band_bytes <= CACHED_BAND_BYTES
}

/// What takes the place of the tone tables when pixels also change by their place.
#[derive(Clone, Copy)]
struct Wide<'a> {
    lut: &'a WideLut,
    local: &'a dyn LocalStage,
}

/// The saturation of a picture with masks that change it.
#[derive(Clone, Copy)]
struct LocalColor<'a> {
    masks: &'a MaskStage,
    /// The global values.
    saturation: i32,
    vibrance: i32,
}

impl LocalColor<'_> {
    /// The pixel `bgr` that lies at `(x, y)` of the source.
    fn apply(&self, x: f64, y: f64, bgr: [u8; 3]) -> [u8; 3] {
        apply_color(self.masks.saturation_at(self.saturation, x, y), self.vibrance, bgr)
    }
}

/// Haze removal, then clarity and texture, the corner light, the masks, and last the stage the caller brought.
struct Stages<'a> {
    haze: Option<Dehaze<'a>>,
    clarity: Option<Clarity<'a>>,
    texture: Option<Texture<'a>>,
    falloff: Option<&'a Falloff>,
    masks: Option<&'a MaskStage>,
    local: Option<&'a dyn LocalStage>,
}

impl LocalStage for Stages<'_> {
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3] {
        let mut out = self.haze.map_or(bgr, |haze| haze.apply(x, y, bgr));
        if self.clarity.is_some() || self.texture.is_some() {
            out = add_detail(self.clarity, self.texture, x, y, bgr, out);
        }
        if let Some(falloff) = self.falloff {
            out = falloff.apply(x, y, out);
        }
        if let Some(masks) = self.masks {
            out = masks.apply(x, y, out);
        }
        self.local.map_or(out, |local| local.apply(x, y, out))
    }

    fn apply_run(&self, x: &[f64], y: &[f64], bgr: &mut WideRun) {
        presence::apply_run(self.haze, self.clarity, self.texture, x, y, bgr);
        if let Some(falloff) = self.falloff {
            falloff.apply_run(x, y, bgr);
        }
        if let Some(masks) = self.masks {
            masks.apply_run(x, y, bgr);
        }
        if let Some(local) = self.local {
            local.apply_run(x, y, bgr);
        }
    }
}

/// The analyses a plan asked for.
#[derive(Default)]
struct Planes {
    haze: Option<Arc<Haze>>,
    clarity: Option<Arc<Analysis>>,
    texture: Option<Arc<TextureBand>>,
}

impl Planes {
    /// The stages of `plan`, with `local` after them.
    fn stages<'a>(&'a self, plan: &'a Plan, local: Option<&'a dyn LocalStage>) -> Stages<'a> {
        let Presence {
            clarity,
            dehaze,
            texture,
        } = plan.presence;
        Stages {
            haze: self.haze.as_deref().and_then(|haze| Dehaze::new(haze, dehaze)),
            clarity: self.clarity.as_deref().and_then(|analysis| match plan.masks.as_ref() {
                Some(masks) => Clarity::with_masks(analysis, clarity, masks),
                None => Clarity::new(analysis, clarity),
            }),
            texture: self.texture.as_deref().and_then(|band| match plan.masks.as_ref() {
                Some(masks) => Texture::with_masks(band, texture, masks),
                None => Texture::new(band, texture),
            }),
            falloff: plan.falloff.as_ref(),
            masks: plan.masks.as_ref(),
            local,
        }
    }
}

/// Where a painted pixel is: `(x, y)` in the result, in a run that starts at `left` and lies at `at` in the source.
#[derive(Clone, Copy)]
struct Place<'a> {
    x: usize,
    y: usize,
    left: usize,
    at: &'a SourceRun,
}

/// What is done to every pixel by itself: the calibration, the tone tables (or the wide stage), the mix, the colour, the
/// grading, then the vignette.
#[derive(Clone, Copy)]
struct Painter<'a> {
    /// Comes before the tone.
    calibration: Option<&'a CalibrationTable>,
    lut: &'a ToneLut,
    /// Replaces `lut`.
    wide: Option<Wide<'a>>,
    mix: Option<&'a MixTable>,
    color: Option<&'a ColorTable>,
    /// Replaces `color`.
    local_color: Option<LocalColor<'a>>,
    grade: Option<&'a GradeTable>,
    vignette: Option<&'a VignetteMap>,
    /// Sees every run as a stage that needs the source position would.
    #[cfg(test)]
    probe: Option<&'a (dyn Fn(usize, usize, SourceRun) + Sync)>,
}

impl Painter<'_> {
    /// Called once before the pixels of a run are painted: the run starts at the pixel `(left, y)` of the result and lies
    /// at `at` in the source.
    fn begin_run(&self, _left: usize, _y: usize, _at: SourceRun) {
        #[cfg(test)]
        if let Some(probe) = self.probe {
            probe(_left, _y, _at);
        }
    }

    /// [`finished`] changes something.
    fn finishes(&self) -> bool {
        self.mix.is_some()
            || self.color.is_some()
            || self.local_color.is_some()
            || self.grade.is_some()
            || self.vignette.is_some()
    }
}

/// [`render_look`] with `local` changing each pixel, by its place in `src`, before the global tone: in the wide range,
/// so that what it lifts over white can still be brought back. A pixel it returns unchanged looks as in [`render_look`].
/// The stage always paints, so there is a new buffer even for a neutral look. `Err` as [`render_tone`].
pub fn render_look_local(
    src: &PixelBuffer,
    look: &Look,
    local: &dyn LocalStage,
) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let cancel = CancelToken::none();
    owned(
        shape_and_paint(src, look, RenderScale::FULL, Some(local), &cancel)?,
        &cancel,
    )
}

/// Why [`render_look_cancellable`] gave no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookError {
    Pixels(PixelBufferError),
    Canceled,
}

impl fmt::Display for LookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pixels(error) => fmt::Display::fmt(error, f),
            Self::Canceled => f.write_str("the render was canceled"),
        }
    }
}

impl std::error::Error for LookError {}

impl From<PixelBufferError> for LookError {
    fn from(error: PixelBufferError) -> Self {
        Self::Pixels(error)
    }
}

/// A new buffer holding `src` adjusted by `recipe`, or `None` when the recipe changes nothing (the caller keeps using `src`:
/// no copy, same object). `Err` only for a disposed source or when the new buffer cannot be allocated.
pub fn render_tone(src: &PixelBuffer, recipe: &ToneRecipe) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let lut = ToneLut::from_recipe(recipe);
    if lut.is_identity() {
        return Ok(None);
    }
    render_with_lut(src, &lut).map(Some)
}

/// Only the crop: a new buffer holding the pixels `crop` keeps of `src`, or `None` when it keeps the whole image (the caller keeps
/// using `src`). `src` must already be upright. `Err` as [`render_tone`].
pub fn render_crop(src: &PixelBuffer, crop: &CropRecipe) -> Result<Option<PixelBuffer>, PixelBufferError> {
    render_edit(src, &ToneRecipe::default(), Some(crop))
}

/// Everything a [`Look`] does, the one entry point of the screen and the export. `None` when nothing changes. `src` must
/// already be upright. `Err` as [`render_tone`].
pub fn render_look(src: &PixelBuffer, look: &Look) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let cancel = CancelToken::none();
    owned(shape_and_paint(src, look, RenderScale::FULL, None, &cancel)?, &cancel)
}

/// [`render_look`] of a buffer at `scale` that stops soon after `cancel`. A canceled token always gives
/// [`LookError::Canceled`], never a picture: it may be filled only in part.
pub fn render_look_cancellable(
    src: &PixelBuffer,
    look: &Look,
    scale: RenderScale,
    cancel: &CancelToken,
) -> Result<Option<PixelBuffer>, LookError> {
    let rendered = shape_and_paint(src, look, scale, None, cancel).and_then(|picture| owned(picture, cancel));
    // Asked after every thread joined.
    if cancel.is_canceled() {
        return Err(LookError::Canceled);
    }
    Ok(rendered?)
}

/// [`render_look_cancellable`] for a caller that only reads its picture. A look that only removes and heals gives the
/// healed picture itself, which the plane cache may hold too: it must not be written.
pub fn render_look_shared(
    src: &PixelBuffer,
    look: &Look,
    scale: RenderScale,
    cancel: &CancelToken,
) -> Result<Option<Arc<PixelBuffer>>, LookError> {
    let rendered = shape_and_paint(src, look, scale, None, cancel);
    // Asked after every thread joined.
    if cancel.is_canceled() {
        return Err(LookError::Canceled);
    }
    Ok(rendered?)
}

/// [`render_look_cancellable`] for a caller that gives its picture up: a picture that keeps its shape is painted over
/// `src` when nothing else holds it, so that no second full-size buffer is made. One that is reshaped has the noise
/// reduction that comes before its local stages done over `src` itself, under the same condition. A shared picture is
/// copied, never written. A look that changes nothing gives `src` back.
pub fn render_look_owned(
    src: Arc<PixelBuffer>,
    look: &Look,
    scale: RenderScale,
    cancel: &CancelToken,
) -> Result<Arc<PixelBuffer>, LookError> {
    let src = heal_owned(src, look, cancel)?;
    // Nothing of the ranges is kept: this buffer may be painted over under its id.
    let mut plan = Plan::of(&src, look, scale, false)?;
    let packed = src.stride() == src.width().saturating_mul(BYTES_PER_PIXEL);
    let rendered = if plan.work() == Work::InPlace && packed {
        match Arc::try_unwrap(src) {
            Ok(buffer) => render_in_place(buffer, &plan, cancel).map(Arc::new),
            Err(shared) => render_or_keep(shared, &plan, cancel),
        }
    } else if plan.work() == Work::NewBuffer && packed {
        render_denoised_in_place(src, &mut plan, cancel)
    } else {
        render_or_keep(src, &plan, cancel)
    };
    // Asked after every thread joined; a buffer painted in part is dropped here.
    if cancel.is_canceled() {
        return Err(LookError::Canceled);
    }
    Ok(rendered?)
}

/// `src` with the removals and spots of `look` applied, or `None` when it has neither. Under a
/// [`plane_cache::PlaneLease`] the picture is kept and given again for the same buffer and [`Look::healing`], so it has
/// one [`PixelBuffer::id`] for the caches after it. `src` is never changed.
pub fn healed_base(
    src: &PixelBuffer,
    look: &Look,
    cancel: &CancelToken,
) -> Result<Option<Arc<PixelBuffer>>, LookError> {
    let healing = look.healing();
    if healing.is_empty() {
        return Ok(None);
    }
    plane_cache::healed(src.id(), &healing, |kept, spots| match kept {
        Some(kept) => grown_copy(kept, spots, cancel),
        None => healed_copy(src, look, spots, cancel),
    })
    .map(Some)
}

/// A new buffer holding `src` healed by the removals of `look` and by `spots`.
fn healed_copy(
    src: &PixelBuffer,
    look: &Look,
    spots: &[StoredSpot],
    cancel: &CancelToken,
) -> Result<PixelBuffer, LookError> {
    let mut copy = render_region(src, whole(src), None, cancel)?;
    heal(&mut copy, look, spots, cancel)?;
    Ok(copy)
}

/// The patches of the removals of `look`, then `spots`, over `image`.
fn heal(image: &mut PixelBuffer, look: &Look, spots: &[StoredSpot], cancel: &CancelToken) -> Result<(), LookError> {
    apply_removals(image, look.removals(), look.raw.clamped(), cancel)?;
    apply_stored(image, spots, cancel)
}

/// A new buffer holding the healed picture `kept` with the spots `tail` it lacked.
fn grown_copy(kept: &PixelBuffer, tail: &[StoredSpot], cancel: &CancelToken) -> Result<PixelBuffer, LookError> {
    let mut copy = render_region(kept, whole(kept), None, cancel)?;
    apply_stored(&mut copy, tail, cancel)?;
    Ok(copy)
}

fn apply_stored(image: &mut PixelBuffer, spots: &[StoredSpot], cancel: &CancelToken) -> Result<(), LookError> {
    let spots: Vec<Spot> = spots.iter().map(Spot::from).collect();
    apply_spots(image, &spots, cancel)
}

/// `src` healed by `look`: over itself when nothing else holds it, else in a copy.
fn heal_owned(src: Arc<PixelBuffer>, look: &Look, cancel: &CancelToken) -> Result<Arc<PixelBuffer>, LookError> {
    if look.healing().is_empty() {
        return Ok(src);
    }
    let healed = match Arc::try_unwrap(src) {
        Ok(mut own) => {
            own.renew_id();
            heal(&mut own, look, look.spots(), cancel)?;
            own
        }
        Err(shared) => healed_copy(&shared, look, look.spots(), cancel)?,
    };
    Ok(Arc::new(healed))
}

/// The new picture of `plan`, or `src` itself when it changes nothing.
fn render_or_keep(
    src: Arc<PixelBuffer>,
    plan: &Plan,
    cancel: &CancelToken,
) -> Result<Arc<PixelBuffer>, PixelBufferError> {
    Ok(match render_plan(&src, plan, None, cancel)? {
        Some(rendered) => Arc::new(rendered),
        None => src,
    })
}

/// [`render_or_keep`] of a reshaping `plan` over a source whose rows have no padding. When nothing else holds it, the
/// noise reduction that comes first is done over the source itself, so that no denoised copy stands beside it.
fn render_denoised_in_place(
    src: Arc<PixelBuffer>,
    plan: &mut Plan,
    cancel: &CancelToken,
) -> Result<Arc<PixelBuffer>, PixelBufferError> {
    if plan.noise_first.is_none() {
        return render_or_keep(src, plan, cancel);
    }
    let src = match Arc::try_unwrap(src) {
        Ok(mut own) => {
            own.renew_id();
            if let Some(noise) = plan.noise_first.take() {
                noise.apply(&mut own, cancel)?;
            }
            plan.planes.buffer = own.id();
            Arc::new(own)
        }
        Err(shared) => shared,
    };
    render_or_keep(src, plan, cancel)
}

/// [`render_plan`] over `buffer` itself, which `plan` does not reshape and whose rows have no padding.
fn render_in_place(
    mut buffer: PixelBuffer,
    plan: &Plan,
    cancel: &CancelToken,
) -> Result<PixelBuffer, PixelBufferError> {
    if let Some(noise) = &plan.noise_first {
        noise.apply(&mut buffer, cancel)?;
    }
    // Not from the cache: this buffer is about to change under its id.
    let planes = plan.analyses(&buffer, false, cancel)?;
    let stages = planes.stages(plan, None);
    paint_over(buffer, plan, &stages, cancel)
}

/// `buffer` painted over itself and finished.
fn paint_over(
    mut buffer: PixelBuffer,
    plan: &Plan,
    stages: &Stages<'_>,
    cancel: &CancelToken,
) -> Result<PixelBuffer, PixelBufferError> {
    if let Some(painter) = plan.painter(Some(stages)) {
        paint_buffer(&mut buffer, painter, plan.positions, cancel)?;
    }
    finish(&mut buffer, plan, cancel)?;
    Ok(buffer)
}

/// Paints every row of `buffer` over itself.
fn paint_buffer(
    buffer: &mut PixelBuffer,
    painter: Painter<'_>,
    positions: Positions,
    cancel: &CancelToken,
) -> Result<(), PixelBufferError> {
    let layout = buffer.layout();
    let stride = usize::try_from(buffer.stride()).unwrap_or(0);
    let pixels = i64::from(buffer.width()) * i64::from(buffer.height());
    for_each_band(buffer.bytes_mut()?, stride, pixels, cancel, |first_row, band| {
        // `chunks_exact_mut(0)` panics.
        if stride == 0 {
            return;
        }
        for (y, row) in (first_row..).zip(band.chunks_exact_mut(stride)) {
            paint_run(layout, painter, 0, y, positions.run(0, y), row);
        }
    });
    Ok(())
}

/// The stages that need the finished buffer: the purple fringe, the detail, the vignette that must come after them, and
/// the grain.
fn finish(buffer: &mut PixelBuffer, plan: &Plan, cancel: &CancelToken) -> Result<(), PixelBufferError> {
    if !plan.needs_finish() || cancel.is_canceled() {
        return Ok(());
    }
    if let Some(defringe) = &plan.defringe {
        defringe.apply(buffer, cancel)?;
    }
    if let Some(detail) = &plan.detail {
        if cancel.is_canceled() {
            return Ok(());
        }
        detail.apply(buffer, cancel)?;
    }
    if let Some(vignette) = plan.vignette.as_ref().filter(|_| plan.vignette_waits()) {
        if cancel.is_canceled() {
            return Ok(());
        }
        let lut = ToneLut::identity();
        let painter = Painter {
            // The pixels are calibrated already.
            calibration: None,
            lut: &lut,
            wide: None,
            mix: None,
            color: None,
            local_color: None,
            grade: None,
            vignette: Some(vignette),
            #[cfg(test)]
            probe: None,
        };
        paint_buffer(buffer, painter, plan.positions, cancel)?;
    }
    if let Some(grain) = &plan.grain {
        if cancel.is_canceled() {
            return Ok(());
        }
        grain.apply(buffer, plan.positions, cancel)?;
    }
    Ok(())
}

/// What a [`Look`] asks of one picture.
struct Plan {
    calibration: Option<CalibrationTable>,
    table: ToneLut,
    /// With presence, corner light, masks or a local stage: every pixel is painted through the stages and these curves.
    wide: Option<WideLut>,
    /// `None` when no mask changes anything.
    masks: Option<MaskStage>,
    /// The global saturation and vibrance, when a mask changes the saturation.
    local_color: Option<(i32, i32)>,
    /// The values that are drawn.
    presence: Presence,
    /// A mask adds to the local contrast or takes from it.
    masked_clarity: bool,
    /// A mask adds to the surface detail or takes from it, on a source large enough for it.
    masked_texture: bool,
    /// Noise reduction that runs before everything else; without a stage of [`Stages`] it is part of `detail`.
    noise_first: Option<DetailPlan>,
    planes: PlaneKey,
    /// The source keeps its content, so what is made of it may be kept, see [`plane_cache`].
    cached: bool,
    /// The development of the source, which the ranges of the masks are taken with.
    raw: RawRecipe,
    mix: Option<MixTable>,
    color: Option<ColorTable>,
    grade: Option<GradeTable>,
    detail: Option<DetailPlan>,
    /// Of the size of the result.
    vignette: Option<VignetteMap>,
    grain: Option<GrainMap>,
    shape: Geometry,
    /// The whole straightened picture.
    full: CropRect,
    /// The part of `full` that is kept.
    rect: CropRect,
    /// Where the pixels of the result lie in the source.
    positions: Positions,
    /// The corner light of the lens.
    falloff: Option<Falloff>,
    /// Distortion and colour edges.
    warp: Option<Warp>,
    defringe: Option<Defringe>,
}

/// What a [`Plan`] does to its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    /// The source is the result.
    Nothing,
    /// Every pixel stays where it is, so it may be painted over the source.
    InPlace,
    NewBuffer,
}

impl Plan {
    /// `Err` when the masks or their ranges cannot be allocated. `cached`: `src` keeps its content, so what the ranges
    /// take from it may be kept, see [`plane_cache`].
    fn of(src: &PixelBuffer, look: &Look, scale: RenderScale, cached: bool) -> Result<Self, PixelBufferError> {
        let calibration = CalibrationTable::of(&look.develop.calibration);
        let table = ToneLut::from_look(&look.tone, &look.develop);
        let mix = MixTable::of(&look.develop.mix);
        let color = ColorTable::of(&look.develop);
        let grade = GradeTable::of(&look.develop.grading);
        let mut presence = look.develop.presence.clamped();
        let textured = src.width().max(src.height()) >= TEXTURE_MIN_LONG_SIDE;
        if !textured {
            presence.texture = 0;
        }
        let falloff = Falloff::of(
            &look.lens,
            look.lens_profile(),
            look.database_profile(),
            src.width(),
            src.height(),
        );
        let masks = match &look.locals {
            Some(locals) => {
                let ranges = ranges_of(src, &locals.masks, look.raw.clamped(), cached)?;
                let plane = |kind: &RangeKind| {
                    let found = ranges.iter().find(|(held, _)| held == kind);
                    found.map(|(_, plane)| Arc::clone(plane))
                };
                let stage =
                    plane_cache::masks(|kept| kept.update_ranged(&locals.masks, src.width(), src.height(), &plane))
                        // Every range has its plane, so only memory can be missing.
                        .map_err(|_| PixelBufferError::OutOfMemory {
                            // At least a byte a pixel.
                            byte_count: i64::from(src.width()) * i64::from(src.height()),
                        })?;
                (!stage.is_empty()).then_some(stage)
            }
            None => None,
        };
        let saturates = look
            .locals
            .as_ref()
            .is_some_and(|locals| locals.masks.iter().any(|mask| mask.on && mask.tone.saturation != 0));
        let local_color = saturates.then(|| {
            let develop = look.develop.clamped();
            (develop.saturation, develop.vibrance)
        });
        let masked_clarity = masks.as_ref().is_some_and(|masks| masks.asks(DetailValue::Clarity));
        let masked_texture = textured && masks.as_ref().is_some_and(|masks| masks.asks(DetailValue::Texture));
        // Some pixels change by their place, before the tone.
        let local = !presence.is_neutral()
            || falloff.is_some()
            || masked_clarity
            || masked_texture
            || masks.as_ref().is_some_and(MaskStage::paints);
        let shape = look.geometry.clamped();
        let (full, rect) = look.kept(src.width(), src.height());
        let warp = Warp::of(
            &look.lens,
            look.lens_profile(),
            look.database_profile(),
            src.width(),
            src.height(),
        );
        let positions = Positions::of(src.width(), src.height(), rect, shape).warped(warp);
        let wanted = look.develop.detail.clamped();
        // What the masks add by place to a detail stage on the pixels at `positions`.
        let plan_of = |detail: &Detail, positions: Positions, takes: &[DetailValue]| match &masks {
            Some(masks) => DetailPlan::of_masked(detail, scale, masks, positions, takes),
            None => DetailPlan::of(detail, scale),
        };
        let (noise_first, detail) = if local {
            let noise = Detail { sharpen: 0, ..wanted };
            let sharpen = Detail {
                noise_luminance: 0,
                noise_color: 0,
                ..wanted
            };
            // Before everything else the noise is taken from the whole upright source.
            let upright = Positions::of(src.width(), src.height(), whole(src), Geometry::default());
            (
                plan_of(&noise, upright, &[DetailValue::Noise]),
                plan_of(&sharpen, positions, &[DetailValue::Sharpness]),
            )
        } else {
            let both = [DetailValue::Noise, DetailValue::Sharpness];
            (None, plan_of(&wanted, positions, &both))
        };
        let (noise, noise_scale, masked_noise) = if noise_first.is_some() {
            let masked = masks.as_ref().map_or(0, MaskStage::noise_key);
            ((wanted.noise_luminance, wanted.noise_color), scale, masked)
        } else {
            ((0, 0), RenderScale::OFF, 0)
        };
        let planes = PlaneKey {
            buffer: src.id(),
            noise,
            scale: noise_scale,
            masked_noise,
        };
        let wide = local.then(|| WideLut::from_look(&look.tone, &look.develop));
        let (across, down) = geometry::turned_size(rect.width, rect.height, shape.turns);
        let vignette = VignetteMap::of(&look.develop.vignette, across, down);
        Ok(Self {
            calibration,
            table,
            wide,
            masks,
            local_color,
            presence,
            masked_clarity,
            masked_texture,
            noise_first,
            planes,
            cached,
            raw: look.raw.clamped(),
            mix,
            color,
            grade,
            detail,
            vignette,
            grain: GrainMap::of(&look.develop.grain, src.width(), src.height(), scale),
            shape,
            full,
            rect,
            positions,
            falloff,
            warp,
            defringe: Defringe::of(&look.lens, src.width(), src.height()),
        })
    }

    /// Something is done to the finished buffer.
    fn needs_finish(&self) -> bool {
        self.vignette_waits() || self.grain.is_some()
    }

    /// A stage of [`finish`] comes before the vignette. Grain follows it pixel by pixel, so it does not make it wait.
    fn vignette_waits(&self) -> bool {
        self.detail.is_some() || self.defringe.is_some()
    }

    /// Every stage is asked here, so one that is added cannot be skipped by one of the ways to render.
    fn work(&self) -> Work {
        if !self.shape.is_neutral() || self.rect != self.full || self.warp.is_some() {
            Work::NewBuffer
        } else if self.wide.is_some() || self.painter(None).is_some() || self.needs_finish() {
            Work::InPlace
        } else {
            Work::Nothing
        }
    }

    /// Reshaping `src` samples it anew, and the result is small enough to be kept unpainted: what a slider of the
    /// tone is dragged over. Quarter turns and a crop alone only copy, so they are not.
    fn keeps_reshaped(&self, src: &PixelBuffer) -> bool {
        let samples = self.shape.straighten != 0 || self.shape.perspective != Default::default() || self.warp.is_some();
        self.cached
            && samples
            && plane_cache::is_leased()
            && i64::from(src.width()) * i64::from(src.height()) <= LIVE_PIXELS
    }

    /// The work done pixel by pixel as the result is filled; `None` copies. A vignette that waits
    /// ([`Plan::vignette_waits`]) is left to [`finish`]. `local` is used only with the wide curves.
    fn painter<'a>(&'a self, local: Option<&'a dyn LocalStage>) -> Option<Painter<'a>> {
        let vignette = self.vignette.as_ref().filter(|_| !self.vignette_waits());
        let wide = self.wide.as_ref().zip(local).map(|(lut, local)| Wide { lut, local });
        let local_color = self
            .masks
            .as_ref()
            .zip(self.local_color)
            .map(|(masks, (saturation, vibrance))| LocalColor {
                masks,
                saturation,
                vibrance,
            });
        let color = self.color.as_ref().filter(|_| local_color.is_none());
        let paints = self.calibration.is_some()
            || !self.table.is_identity()
            || wide.is_some()
            || self.mix.is_some()
            || color.is_some()
            || local_color.is_some()
            || self.grade.is_some()
            || vignette.is_some();
        paints.then_some(Painter {
            calibration: self.calibration.as_ref(),
            lut: &self.table,
            wide,
            mix: self.mix.as_ref(),
            color,
            local_color,
            grade: self.grade.as_ref(),
            vignette,
            #[cfg(test)]
            probe: None,
        })
    }

    /// The analyses of `base`, the source after `noise_first`; one is `None` without its value, and after a cancel,
    /// when the caller drops the picture anyway. `cached`: `base` stands for an unchanged source, see [`plane_cache`].
    fn analyses(&self, base: &PixelBuffer, cached: bool, cancel: &CancelToken) -> Result<Planes, PixelBufferError> {
        let Presence {
            clarity,
            dehaze,
            texture,
        } = self.presence;
        // The most each analysis can ask for.
        let band_bytes = band_bytes(base.width(), base.height());
        let plane_bytes = 4 * (PLANE_LONG_SIDE * PLANE_LONG_SIDE) as i64;
        // The planes of clarity are needed where only a mask asks for it.
        let clarity = if self.masked_clarity { 1 } else { clarity };
        // So is the band of texture.
        let texture = if self.masked_texture { 1 } else { texture };
        Ok(Planes {
            haze: self.analysis(dehaze, cached, plane_bytes, || Haze::of(base, cancel))?,
            clarity: self.analysis(clarity, cached, plane_bytes, || Analysis::of(base, cancel))?,
            texture: self.analysis(texture, cached && keeps_band(band_bytes), band_bytes, || {
                TextureBand::of(base, cancel)
            })?,
        })
    }

    fn analysis<T: Any + Send + Sync>(
        &self,
        value: i32,
        cached: bool,
        byte_count: i64,
        make: impl FnOnce() -> Result<T, AnalysisError>,
    ) -> Result<Option<Arc<T>>, PixelBufferError> {
        if value == 0 {
            return Ok(None);
        }
        let made = if cached {
            plane_cache::planes(self.planes, make)
        } else {
            make().map(Arc::new)
        };
        match made {
            Ok(made) => Ok(Some(made)),
            Err(AnalysisError::Canceled) => Ok(None),
            Err(AnalysisError::Disposed) => Err(PixelBufferError::Disposed),
            Err(AnalysisError::Memory) => Err(PixelBufferError::OutOfMemory { byte_count }),
        }
    }
}

/// What the ranges of `masks` take from `src`, the upright source before anything is painted; nothing, and no work,
/// without a range on a mask that is on and has a value.
fn ranges_of(
    src: &PixelBuffer,
    masks: &[Arc<Mask>],
    raw: RawRecipe,
    cached: bool,
) -> Result<RangePlanes, PixelBufferError> {
    let kinds: Vec<&RangeKind> = masks
        .iter()
        .filter(|mask| mask.on && mask.tone != MaskTone::default())
        .filter_map(|mask| mask.range.as_ref())
        .map(|range| &range.kind)
        .collect();
    if kinds.is_empty() {
        return Ok(RangePlanes::new());
    }
    plane_cache::range_planes(src.id(), raw, &kinds, cached, || RangeMap::of(src, &raw))
}

/// The work of [`render_look`]. After a cancel the buffer is incomplete or missing, so only a caller that asks the token
/// may cancel.
fn shape_and_paint(
    src: &PixelBuffer,
    look: &Look,
    scale: RenderScale,
    local: Option<&dyn LocalStage>,
    cancel: &CancelToken,
) -> Result<Option<Arc<PixelBuffer>>, PixelBufferError> {
    let healed = match healed_base(src, look, cancel) {
        Ok(healed) => healed,
        // The caller asks the token.
        Err(LookError::Canceled) => return Ok(None),
        Err(LookError::Pixels(error)) => return Err(error),
    };
    let base = healed.as_deref().unwrap_or(src);
    let mut plan = Plan::of(base, look, scale, true)?;
    if local.is_some() {
        plan.wide = Some(WideLut::from_look(&look.tone, &look.develop));
    }
    let rendered = render_plan(base, &plan, local, cancel)?;
    // Without another stage the healing is all there is.
    Ok(rendered.map(Arc::new).or(healed))
}

/// `picture` as a buffer of the caller's own: copied when the plane cache holds it too.
fn owned(picture: Option<Arc<PixelBuffer>>, cancel: &CancelToken) -> Result<Option<PixelBuffer>, PixelBufferError> {
    picture
        .map(|picture| Arc::try_unwrap(picture).or_else(|kept| render_region(&kept, whole(&kept), None, cancel)))
        .transpose()
}

#[cfg(test)]
thread_local! {
    /// Denoised copies made by [`render_plan`] on this thread.
    static DENOISED_COPIES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A new buffer for `plan`, or `None` when it changes nothing.
fn render_plan(
    src: &PixelBuffer,
    plan: &Plan,
    local: Option<&dyn LocalStage>,
    cancel: &CancelToken,
) -> Result<Option<PixelBuffer>, PixelBufferError> {
    if plan.work() == Work::Nothing {
        return Ok(None);
    }
    // The source after noise reduction: this render's own copy, or the one the plane cache holds, which is only read.
    let (mut own, mut kept) = (None, None);
    if let Some(noise) = &plan.noise_first {
        let make = || -> Result<PixelBuffer, PixelBufferError> {
            #[cfg(test)]
            DENOISED_COPIES.set(DENOISED_COPIES.get() + 1);
            let mut copy = render_region(src, whole(src), None, cancel)?;
            noise.apply(&mut copy, cancel)?;
            Ok(copy)
        };
        // Only a small picture is kept: what a slider is dragged over.
        if plane_cache::is_leased() && i64::from(src.width()) * i64::from(src.height()) <= LIVE_PIXELS {
            kept = Some(plane_cache::denoised((plan.planes, plan.raw), cancel, make)?);
        } else {
            own = Some(make()?);
        }
    }
    let planes = plan.analyses(own.as_ref().or(kept.as_deref()).unwrap_or(src), true, cancel)?;
    let stages = planes.stages(plan, local);
    let own = match own {
        // The copy is this render's own: no further buffer.
        Some(copy) if plan.work() == Work::InPlace => return paint_over(copy, plan, &stages, cancel).map(Some),
        own => own,
    };
    let src = own.as_ref().or(kept.as_deref()).unwrap_or(src);
    let painter = plan.painter(Some(&stages));
    let kept = if plan.keeps_reshaped(src) {
        let key = ReshapeKey {
            buffer: src.id(),
            rect: plan.rect,
            shape: plan.shape,
            warp: plan.warp,
        };
        plane_cache::reshaped(key, cancel, || {
            geometry::reshape(src, plan.rect, plan.shape, plan.warp, &|_, _, _, _| {}, cancel)
        })?
    } else {
        None
    };
    let mut rendered = if let Some(kept) = kept {
        let mut copy = render_region(&kept, whole(&kept), None, cancel)?;
        if let Some(painter) = painter {
            paint_buffer(&mut copy, painter, plan.positions, cancel)?;
        }
        copy
    } else if !plan.shape.is_neutral() || plan.warp.is_some() {
        let layout = src.layout();
        let paint = |left: usize, row: usize, run: &mut [u8], at: SourceRun| {
            if let Some(painter) = painter {
                paint_run(layout, painter, left, row, at, run);
            }
        };
        geometry::reshape(src, plan.rect, plan.shape, plan.warp, &paint, cancel)?
    } else {
        render_region(src, plan.rect, painter, cancel)?
    };
    finish(&mut rendered, plan, cancel)?;
    Ok(Some(rendered))
}

/// Crop, then tone: [`render_look`] with nothing else set.
pub fn render_edit(
    src: &PixelBuffer,
    tone: &ToneRecipe,
    crop: Option<&CropRecipe>,
) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let look = Look {
        tone: *tone,
        crop: crop.copied(),
        ..Look::default()
    };
    render_look(src, &look)
}

/// A new buffer holding `src` mapped through `lut`, even when `lut` is the identity.
pub fn render_with_lut(src: &PixelBuffer, lut: &ToneLut) -> Result<PixelBuffer, PixelBufferError> {
    let painter = Painter {
        calibration: None,
        lut,
        wide: None,
        mix: None,
        color: None,
        local_color: None,
        grade: None,
        vignette: None,
        #[cfg(test)]
        probe: None,
    };
    render_region(src, whole(src), Some(painter), &CancelToken::none())
}

fn whole(src: &PixelBuffer) -> CropRect {
    CropRect {
        x: 0,
        y: 0,
        width: src.width(),
        height: src.height(),
    }
}

/// A new `rect.width` x `rect.height` buffer of the pixels of `rect` (inside `src`), painted if there is a `painter`.
fn render_region(
    src: &PixelBuffer,
    rect: CropRect,
    painter: Option<Painter<'_>>,
    cancel: &CancelToken,
) -> Result<PixelBuffer, PixelBufferError> {
    let source = src.bytes()?;
    let layout = src.layout();
    let mut dst = PixelBuffer::allocate(rect.width, rect.height, layout)?;
    let src_stride = usize::try_from(src.stride()).unwrap_or(0);
    let stride = usize::try_from(dst.stride()).unwrap_or(0);
    // Byte position of the rectangle: `left` inside each source row, `top` before the first row.
    let left = usize::try_from(rect.x)
        .unwrap_or(0)
        .saturating_mul(BYTES_PER_PIXEL as usize);
    let top = usize::try_from(rect.y).unwrap_or(0).saturating_mul(src_stride);
    let source = source.get(top..).unwrap_or(&[]);
    let pixels = i64::from(rect.width) * i64::from(rect.height);
    let target = dst.bytes_mut()?;
    let positions = Positions::of(src.width(), src.height(), rect, Geometry::default());
    for_each_band(target, stride, pixels, cancel, |first_row, band| {
        let from = source.get(first_row.saturating_mul(src_stride)..).unwrap_or(&[]);
        region_rows(
            layout, painter, positions, first_row, from, src_stride, left, band, stride,
        );
    });
    Ok(dst)
}

/// Calls `work(first_row, band)` until every row of `target` (rows of `stride` elements, `pixels` pixels in all) is done. A
/// large image is cut into more bands than there are threads and each thread, this one too, takes the next one, until
/// `cancel`: then rows are left undone.
pub(crate) fn for_each_band<T: Send>(
    target: &mut [T],
    stride: usize,
    pixels: i64,
    cancel: &CancelToken,
    work: impl Fn(usize, &mut [T]) + Sync,
) {
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let threads = worker_count(pixels, stride, available);
    if threads <= 1 {
        work(0, target);
        return;
    }
    // `worker_count` gives 1 without a stride, so neither divisor is zero.
    let band_rows = (target.len() / stride)
        .div_ceil(threads.saturating_mul(BANDS_PER_THREAD))
        .max(1);
    let bands = Mutex::new(target.chunks_mut(stride.saturating_mul(band_rows)).enumerate());
    let take = || {
        while !cancel.is_canceled() {
            // The lock is held only to take a band.
            let next = bands.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((index, band)) = next else {
                break;
            };
            work(index.saturating_mul(band_rows), band);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(take);
        }
        take();
    });
}

/// Paints every pixel of `run`, whole pixels, over itself. The run starts at pixel `(left, y)` of the result and lies at
/// `at` in the source.
fn paint_run(layout: PixelLayout, painter: Painter<'_>, left: usize, y: usize, at: SourceRun, run: &mut [u8]) {
    painter.begin_run(left, y, at);
    if let Some(wide) = painter.wide {
        return paint_wide(layout, painter, wide, left, y, at, run);
    }
    let pixels = (left..).zip(run.chunks_exact_mut(BYTES_PER_PIXEL as usize));
    let place = |x| Place { x, y, left, at: &at };
    match layout {
        PixelLayout::Bgr32 => {
            for (x, pixel) in pixels {
                let [blue, green, red] = painted(painter, place(x), [pixel[0], pixel[1], pixel[2]]);
                pixel[0] = blue;
                pixel[1] = green;
                pixel[2] = red;
            }
        }
        PixelLayout::Pbgra32 => {
            for (x, pixel) in pixels {
                let from = [pixel[0], pixel[1], pixel[2], pixel[3]];
                paint_premultiplied(painter, place(x), &from, pixel);
            }
        }
    }
}

/// Fills every row of `target`, which starts at row `first_row` of the result, from the next row of `source`, starting
/// `left` bytes into it.
#[allow(clippy::too_many_arguments)] // Two strided rectangles of one band, and where the band lies.
fn region_rows(
    layout: PixelLayout,
    painter: Option<Painter<'_>>,
    positions: Positions,
    first_row: usize,
    source: &[u8],
    src_stride: usize,
    left: usize,
    target: &mut [u8],
    stride: usize,
) {
    // `chunks_exact(0)` panics.
    if src_stride == 0 || stride == 0 {
        return;
    }
    let rows = source.chunks_exact(src_stride).zip(target.chunks_exact_mut(stride));
    for (y, (from, to)) in (first_row..).zip(rows) {
        let Some(from) = from.get(left..left.saturating_add(to.len())) else {
            return;
        };
        match painter {
            Some(painter) => paint_rows(layout, painter, y, positions.run(0, y), from, to),
            None => to.copy_from_slice(from),
        }
    }
}

/// [`paint_run`] through the wide stage, [`RUN_PIXELS`] pixels at a time.
fn paint_wide(
    layout: PixelLayout,
    painter: Painter<'_>,
    wide: Wide<'_>,
    left: usize,
    y: usize,
    at: SourceRun,
    run: &mut [u8],
) {
    let (mut across, mut down) = ([0.0; RUN_PIXELS], [0.0; RUN_PIXELS]);
    let mut values: WideRun = [[0; RUN_PIXELS]; 3];
    let mut colours = [[0; 3]; RUN_PIXELS];
    let finishes = painter.finishes();
    for (part, pixels) in run.chunks_mut(RUN_PIXELS * BYTES_PER_PIXEL as usize).enumerate() {
        let first = part * RUN_PIXELS;
        let count = pixels.len() / BYTES_PER_PIXEL as usize;
        let (across, down) = (&mut across[..count], &mut down[..count]);
        let colours = &mut colours[..count];
        at.fill(first, across, down);
        read_colours(layout, pixels, colours);
        if let Some(calibration) = painter.calibration {
            for colour in colours.iter_mut() {
                *colour = calibration.apply(*colour);
            }
        }
        spread(colours, &mut values);
        wide.local.apply_run(across, down, &mut values);
        wide.lut.apply_run(&values, colours);
        if finishes {
            for (x, colour) in (left + first..).zip(colours.iter_mut()) {
                *colour = finished(painter, Place { x, y, left, at: &at }, *colour);
            }
        }
        write_colours(layout, colours, pixels);
    }
}

/// The colours of `pixels`, not premultiplied; that of a fully transparent one has no meaning.
fn read_colours(layout: PixelLayout, pixels: &[u8], colours: &mut [[u8; 3]]) {
    let pixels = pixels.chunks_exact(BYTES_PER_PIXEL as usize);
    match layout {
        PixelLayout::Bgr32 => {
            for (colour, pixel) in colours.iter_mut().zip(pixels) {
                *colour = [pixel[0], pixel[1], pixel[2]];
            }
        }
        PixelLayout::Pbgra32 => {
            for (colour, pixel) in colours.iter_mut().zip(pixels) {
                *colour = [pixel[0], pixel[1], pixel[2]];
                if !matches!(pixel[3], 0 | 255) {
                    *colour = colour.map(|value| unpremultiply(value, pixel[3]));
                }
            }
        }
    }
}

/// The wide values of `colours`, channel by channel.
fn spread(colours: &[[u8; 3]], values: &mut WideRun) {
    let [blue, green, red] = values;
    let to = blue.iter_mut().zip(green).zip(red);
    for (((blue, green), red), colour) in to.zip(colours) {
        *blue = wide_of(colour[0]);
        *green = wide_of(colour[1]);
        *red = wide_of(colour[2]);
    }
}

/// The inverse of [`read_colours`]; a fully transparent pixel is left as it is.
fn write_colours(layout: PixelLayout, colours: &[[u8; 3]], pixels: &mut [u8]) {
    let pixels = pixels.chunks_exact_mut(BYTES_PER_PIXEL as usize);
    match layout {
        PixelLayout::Bgr32 => {
            for (pixel, colour) in pixels.zip(colours) {
                pixel[..3].copy_from_slice(colour);
            }
        }
        PixelLayout::Pbgra32 => {
            for (pixel, colour) in pixels.zip(colours) {
                match pixel[3] {
                    0 => {}
                    255 => pixel[..3].copy_from_slice(colour),
                    alpha => pixel[..3].copy_from_slice(&colour.map(|value| premultiply(value, alpha))),
                }
            }
        }
    }
}

/// Threads for an image of `pixels` pixels whose rows are `stride` bytes, on a machine with `available` hardware threads: 1 below
/// [`PARALLEL_MIN_PIXELS`] or without a stride, else `available` limited to `1..=`[`MAX_THREADS`].
pub fn worker_count(pixels: i64, stride: usize, available: usize) -> usize {
    if pixels >= PARALLEL_MIN_PIXELS && stride > 0 {
        available.clamp(1, MAX_THREADS)
    } else {
        1
    }
}

/// Fills row `y` of the result, `target`, from `source`. The row lies at `at` in the source picture.
fn paint_rows(layout: PixelLayout, painter: Painter<'_>, y: usize, at: SourceRun, source: &[u8], target: &mut [u8]) {
    if painter.wide.is_some() {
        target.copy_from_slice(source);
        return paint_run(layout, painter, 0, y, at, target);
    }
    painter.begin_run(0, y, at);
    let pixels = source
        .chunks_exact(BYTES_PER_PIXEL as usize)
        .zip(target.chunks_exact_mut(BYTES_PER_PIXEL as usize))
        .enumerate();
    let place = |x| Place { x, y, left: 0, at: &at };
    match layout {
        PixelLayout::Bgr32 => {
            for (x, (from, to)) in pixels {
                let [blue, green, red] = painted(painter, place(x), [from[0], from[1], from[2]]);
                to[0] = blue;
                to[1] = green;
                to[2] = red;
                to[3] = from[3];
            }
        }
        PixelLayout::Pbgra32 => {
            for (x, (from, to)) in pixels {
                paint_premultiplied(painter, place(x), from, to);
            }
        }
    }
}

/// The opaque pixel at `place`, blue first, without a wide stage: the calibration, the tables, then [`finished`].
fn painted(painter: Painter<'_>, place: Place<'_>, bgr: [u8; 3]) -> [u8; 3] {
    let bgr = painter.calibration.map_or(bgr, |calibration| calibration.apply(bgr));
    let toned = [
        painter.lut.blue[usize::from(bgr[0])],
        painter.lut.green[usize::from(bgr[1])],
        painter.lut.red[usize::from(bgr[2])],
    ];
    finished(painter, place, toned)
}

/// What follows the tone of the opaque pixel at `place`: the mix, the colour, the grading, the vignette.
fn finished(painter: Painter<'_>, place: Place<'_>, mut pixel: [u8; 3]) -> [u8; 3] {
    if let Some(mix) = painter.mix {
        pixel = mix.apply(pixel);
    }
    if let Some(color) = painter.color {
        pixel = color.apply(pixel);
    }
    if let Some(color) = painter.local_color {
        let (x, y) = place.at.at(place.x - place.left);
        pixel = color.apply(x, y, pixel);
    }
    if let Some(grade) = painter.grade {
        pixel = grade.apply(pixel);
    }
    if let Some(vignette) = painter.vignette {
        pixel = vignette.apply(place.x, place.y, pixel);
    }
    pixel
}

fn paint_premultiplied(painter: Painter<'_>, place: Place<'_>, from: &[u8], to: &mut [u8]) {
    let alpha = from[3];
    to[3] = alpha;
    match alpha {
        0 => {
            to[0] = from[0];
            to[1] = from[1];
            to[2] = from[2];
        }
        255 => {
            let [blue, green, red] = painted(painter, place, [from[0], from[1], from[2]]);
            to[0] = blue;
            to[1] = green;
            to[2] = red;
        }
        _ => {
            let straight = [
                unpremultiply(from[0], alpha),
                unpremultiply(from[1], alpha),
                unpremultiply(from[2], alpha),
            ];
            let [blue, green, red] = painted(painter, place, straight);
            to[0] = premultiply(blue, alpha);
            to[1] = premultiply(green, alpha);
            to[2] = premultiply(red, alpha);
        }
    }
}

/// `min(255, round(colour * 255 / alpha))` for `alpha` in `1..=254` (`alpha` 0 is never passed: such a pixel is copied).
pub fn unpremultiply(colour: u8, alpha: u8) -> u8 {
    let alpha = u32::from(alpha);
    let value = (u32::from(colour) * 255 + alpha / 2) / alpha;
    u8::try_from(value.min(255)).unwrap_or(u8::MAX)
}

/// `round(colour * alpha / 255)`; never above `alpha`.
pub fn premultiply(colour: u8, alpha: u8) -> u8 {
    let value = (u32::from(colour) * u32::from(alpha) + 127) / 255;
    u8::try_from(value).unwrap_or(alpha)
}

#[cfg(test)]
mod run_tests;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::{Detail, DevelopTone, Geometry, Grain, Vignette, geometry};
    use super::*;

    #[test]
    fn grain_alone_does_not_hold_the_vignette_back_for_a_pass_of_its_own() {
        let source = PixelBuffer::allocate(96, 64, PixelLayout::Bgr32).expect("allocate");
        for (sharpen, waits) in [(0, false), (50, true)] {
            let look = Look {
                develop: DevelopTone {
                    vignette: Vignette {
                        amount: -80,
                        ..Vignette::default()
                    },
                    grain: Grain {
                        amount: 80,
                        seed: 3,
                        ..Grain::default()
                    },
                    detail: Detail {
                        sharpen,
                        ..Detail::default()
                    },
                    ..DevelopTone::default()
                },
                ..Look::default()
            };

            let plan = Plan::of(&source, &look, RenderScale::FULL, true).expect("plan");

            let painted = plan.painter(None).is_some_and(|painter| painter.vignette.is_some());
            assert_eq!(painted, !waits, "sharpen {sharpen}");
            assert!(plan.needs_finish());
        }
    }

    #[test]
    fn the_texture_band_of_a_45_megapixel_photo_is_kept_and_one_above_67_is_not() {
        for (width, height, kept) in [
            (8256, 5504, true),
            (5504, 8256, true),
            (8192, 8192, true),
            (8192, 8193, false),
            (11_648, 8736, false),
            (i32::MAX, i32::MAX, false),
        ] {
            assert_eq!(keeps_band(band_bytes(width, height)), kept, "{width}x{height}");
        }
    }

    #[test]
    fn a_reshaped_picture_of_its_own_is_denoised_without_a_copy() {
        let shapes = [
            Geometry {
                turns: 1,
                ..Geometry::default()
            },
            Geometry {
                straighten: 300,
                ..Geometry::default()
            },
        ];
        for geometry in shapes {
            let look = Look {
                geometry,
                develop: DevelopTone {
                    presence: Presence {
                        clarity: 40,
                        ..Presence::default()
                    },
                    detail: Detail {
                        noise_luminance: 60,
                        ..Detail::default()
                    },
                    ..DevelopTone::default()
                },
                ..Look::default()
            };
            let picture = || Arc::new(PixelBuffer::allocate(96, 64, PixelLayout::Bgr32).expect("allocate"));
            let copies = |src: Arc<PixelBuffer>| {
                let before = DENOISED_COPIES.get();
                render_look_owned(src, &look, RenderScale::FULL, &CancelToken::none()).expect("render");
                DENOISED_COPIES.get() - before
            };
            let shared = picture();

            assert_eq!(copies(picture()), 0, "{geometry:?}");
            assert_eq!(copies(Arc::clone(&shared)), 1, "{geometry:?}");
        }
    }

    #[test]
    fn a_cancel_from_inside_a_band_stops_the_threads_taking_more() {
        let stride = 4096;
        let rows = 1024;
        let mut target = vec![0_u8; stride * rows];
        let cancel = CancelToken::new();
        let calls = AtomicUsize::new(0);
        let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let threads = worker_count(PARALLEL_MIN_PIXELS, stride, available);

        for_each_band(&mut target, stride, PARALLEL_MIN_PIXELS, &cancel, |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            cancel.cancel();
        });

        // Each thread has at most the band it was taking when the first one canceled; there are four times as many.
        let calls = calls.load(Ordering::SeqCst);
        assert!((1..=threads).contains(&calls), "{calls} bands, {threads} threads");
    }

    #[test]
    fn a_cancel_stops_a_turned_picture_after_its_row_of_tiles() {
        // Turned: 64 x 96, so 2 tiles across and 3 down, on one thread.
        let source = PixelBuffer::allocate(96, 64, PixelLayout::Bgr32).expect("allocate");
        let shape = Geometry {
            turns: 1,
            ..Geometry::default()
        };
        let rect = whole(&source);
        for (canceled, expected) in [(false, 192), (true, 64)] {
            let cancel = CancelToken::new();
            let runs = AtomicUsize::new(0);
            let finish = |_: usize, _: usize, _: &mut [u8], _: SourceRun| {
                runs.fetch_add(1, Ordering::SeqCst);
                if canceled {
                    cancel.cancel();
                }
            };

            geometry::reshape(&source, rect, shape, None, &finish, &cancel).expect("reshape");

            assert_eq!(runs.load(Ordering::SeqCst), expected, "canceled: {canceled}");
        }
    }

    #[test]
    fn every_run_of_a_shaped_picture_says_where_it_lies() {
        // Above the size that is split between threads, so a band does not start at row 0.
        let source = PixelBuffer::allocate(1280, 1024, PixelLayout::Bgr32).expect("allocate");
        for (turns, straighten) in [(0, 0), (1, 0), (2, 0), (3, 0), (0, 300), (1, -300)] {
            let shape = Geometry {
                turns,
                straighten,
                ..Geometry::default()
            };
            let (width, height) = geometry::straightened_size(source.width(), source.height(), straighten);
            let rect = CropRect {
                x: 0,
                y: 0,
                width,
                height,
            };
            let runs = Mutex::new(Vec::new());
            let finish = |left: usize, row: usize, run: &mut [u8], at: SourceRun| {
                let mut runs = runs.lock().unwrap_or_else(PoisonError::into_inner);
                runs.push((left, row, run.len() / BYTES_PER_PIXEL as usize, at));
            };

            let shaped = geometry::reshape(&source, rect, shape, None, &finish, &CancelToken::none()).expect("reshape");

            let across = usize::try_from(shaped.width()).expect("width");
            let down = usize::try_from(shaped.height()).expect("height");
            assert!(across * down >= 1 << 20, "{across}x{down}");
            let mut covered = vec![0_u8; across * down];
            let look = Look {
                geometry: shape,
                ..Look::default()
            };
            for (left, row, pixels, at) in runs.into_inner().unwrap_or_else(PoisonError::into_inner) {
                assert!(left + pixels <= across && row < down, "{left} {row} {pixels}");
                for index in [0, pixels - 1] {
                    assert_at(&look, &source, (left + index, row), at.at(index));
                }
                for seen in &mut covered[row * across + left..row * across + left + pixels] {
                    *seen += 1;
                }
            }
            assert!(
                covered.iter().all(|&seen| seen == 1),
                "turns {turns} straighten {straighten}"
            );
        }
    }

    /// `actual` is where `look` says the pixel `shown` of the result lies, moved into the source.
    fn assert_at(look: &Look, source: &PixelBuffer, shown: (usize, usize), actual: (f64, f64)) {
        let (x, y) = look.source_point(shown.0 as f64, shown.1 as f64, source.width(), source.height());
        let expected = (
            x.clamp(0.0, f64::from(source.width() - 1)),
            y.clamp(0.0, f64::from(source.height() - 1)),
        );
        assert!(
            (actual.0 - expected.0).abs() < 1e-3 && (actual.1 - expected.1).abs() < 1e-3,
            "{shown:?}: {actual:?} for {expected:?}"
        );
    }

    #[test]
    fn a_painted_run_gets_its_source_position_copied_cropped_and_over_itself() {
        // Above the size that is split between threads, so a band does not start at row 0.
        let source = PixelBuffer::allocate(1300, 1100, PixelLayout::Bgr32).expect("allocate");
        let crop = CropRecipe {
            size: 950,
            offset_x: 600,
            offset_y: -200,
            ..CropRecipe::default()
        };
        let look = Look {
            crop: Some(crop),
            ..Look::default()
        };
        let runs = Mutex::new(Vec::new());
        let probe = |left: usize, row: usize, at: SourceRun| {
            runs.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((left, row, at));
        };
        let lut = ToneLut::identity();
        let painter = Painter {
            calibration: None,
            lut: &lut,
            wide: None,
            mix: None,
            color: None,
            local_color: None,
            grade: None,
            vignette: None,
            probe: Some(&probe),
        };
        let seen = |look: &Look, rows: i32, width: i32| {
            let mut runs = runs.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(runs.len(), usize::try_from(rows).expect("rows"));
            let last = usize::try_from(width - 1).expect("width");
            for (left, row, at) in runs.drain(..) {
                for index in [0, last] {
                    assert_at(look, &source, (left + index, row), at.at(index));
                }
            }
        };
        let cancel = CancelToken::none();

        let (_, rect) = look.kept(source.width(), source.height());
        assert!(rect.x > 0 && rect.y > 0);
        assert!(i64::from(rect.width) * i64::from(rect.height) >= PARALLEL_MIN_PIXELS);
        render_region(&source, rect, Some(painter), &cancel).expect("region");
        seen(&look, rect.height, rect.width);

        let mut buffer = PixelBuffer::allocate(1300, 1100, PixelLayout::Bgr32).expect("allocate");
        let positions = Plan::of(&source, &Look::default(), RenderScale::FULL, true)
            .expect("plan")
            .positions;
        paint_buffer(&mut buffer, painter, positions, &cancel).expect("paint");
        seen(&Look::default(), source.height(), source.width());

        // The pass after the detail stage paints a finished shape over itself.
        let turned = Look {
            geometry: Geometry {
                turns: 1,
                straighten: 0,
                ..Geometry::default()
            },
            ..look
        };
        let plan = Plan::of(&source, &turned, RenderScale::FULL, true).expect("plan");
        let (width, height) = geometry::turned_size(plan.rect.width, plan.rect.height, 1);
        let mut shaped = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
        paint_buffer(&mut shaped, painter, plan.positions, &cancel).expect("paint");
        seen(&turned, height, width);
    }

    #[test]
    fn a_kept_reshaped_picture_gives_the_bytes_of_an_uncached_render() {
        use super::super::plane_cache::PlaneCache;
        use super::super::{Perspective, Presence};

        let source = |layout, salt: usize| {
            let mut buffer = PixelBuffer::allocate(331, 217, layout).expect("allocate");
            for (index, byte) in buffer.bytes_mut().expect("bytes").iter_mut().enumerate() {
                *byte = ((index.wrapping_add(salt)).wrapping_mul(2_654_435_761) >> 9) as u8;
            }
            buffer
        };
        for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
            let cache = Arc::new(PlaneCache::default());
            let lease = cache.lease();
            let mut picture = source(layout, 0);
            let mut look = Look {
                geometry: Geometry {
                    straighten: 250,
                    ..Geometry::default()
                },
                ..Look::default()
            };
            // Renders without the cache and three times with it; `made`: whether the shape is new, so that the second
            // of those makes the picture it keeps.
            let check = |picture: &PixelBuffer, look: &Look, made: u64, step: &str| {
                let plain = render_look(picture, look).expect("render").expect("edited");
                for expected in [0, made, 0] {
                    let before = cache.reshaped_made();
                    let kept = lease
                        .run(|| render_look(picture, look))
                        .expect("render")
                        .expect("edited");
                    assert_eq!((kept.width(), kept.height()), (plain.width(), plain.height()), "{step}");
                    assert!(
                        kept.bytes().expect("bytes") == plain.bytes().expect("bytes"),
                        "{layout:?} {step}"
                    );
                    assert_eq!(cache.reshaped_made() - before, expected, "{layout:?} {step}");
                }
            };

            check(&picture, &look, 1, "first");
            look.tone.exposure = 60;
            check(&picture, &look, 0, "tone");
            look.develop.grain = Grain {
                amount: 70,
                ..Grain::default()
            };
            check(&picture, &look, 0, "grain");
            look.develop.vignette.amount = -50;
            check(&picture, &look, 0, "vignette");
            look.geometry.straighten = -310;
            check(&picture, &look, 1, "straighten");
            look.geometry.turns = 1;
            check(&picture, &look, 1, "turns");
            look.geometry.perspective = Perspective {
                vertical: 30,
                ..Perspective::default()
            };
            check(&picture, &look, 1, "perspective");
            look.lens.distortion = 45;
            check(&picture, &look, 1, "distortion");
            look.lens.ca_red = 60;
            check(&picture, &look, 1, "colour edges");
            look.crop = Some(CropRecipe {
                ratio_width: 1,
                ratio_height: 1,
                ..CropRecipe::default()
            });
            check(&picture, &look, 1, "crop");
            look.develop.detail.noise_luminance = 40;
            check(&picture, &look, 0, "noise reduction that runs after");
            // With a local stage the noise is taken out before the reshaping.
            look.develop.presence = Presence {
                clarity: 40,
                ..Presence::default()
            };
            check(&picture, &look, 1, "noise reduction that runs first");
            look.tone.exposure = -20;
            check(&picture, &look, 0, "tone over a denoised picture");
            look.develop.detail.noise_luminance = 80;
            check(&picture, &look, 1, "noise reduction amount");
            picture = source(layout, 91);
            check(&picture, &look, 1, "another source");

            cache.clear();
            let before = cache.reshaped_made();
            drop(lease.run(|| render_look(&picture, &look)));
            drop(lease.run(|| render_look(&picture, &look)));
            assert_eq!(cache.reshaped_made(), before, "a cleared lease keeps nothing");
        }
    }
}
