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
//! What is good already stays: a bright photo is darkened only when detail is lost at the top, contrast is added only
//! as far as the range is unused, colour is raised a little, nothing new is clipped on the rendered picture, and a mild
//! cast, which may be the mood of the scene, is only partly taken away. Faded photos are the exception for the exposure,
//! and a photo that is only just faded is treated in part as one.
//!
//! Measured on 64 real photos: the tone values suit photos that are not faded. For the white balance, of the estimators
//! tried against casts of 7 to 18 degrees that were put on the photos, grey edge was best (median angle left 3.6 to 4.3
//! degrees); sunsets measure 15 to 43 degrees towards red. A faded photo and fog both have a high black point, but only
//! the faded one has fine detail in most of the frame.
//!
//! Skin keeps its colour and depth. Where skin-like colours (a box in YCbCr) make up part of the picture, the white
//! balance turns their hue and takes their colour only so far, and the tone values are taken back towards 0 until their
//! lightness, colour and depth stay near what they were. A warm light on grey things has colours in that box too: the
//! balance is not limited when the estimated light alone explains them. All skin-like pixels are measured together: a
//! large warm area of wood or sand has such colours too, and a small face beside it is then hardly protected.
//!
//! Edges next to a clipped area are left out of the white balance: their colour is the complement of the cast. A sun or a
//! lamp that stays just below clipping is not recognised and can still decide the colour. The black and white sliders do
//! not reach far into the middle tones, so the black point of a photo lifted to 70..100 comes down to about 30..65 only.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelLayout};

use super::color::ColorTable;
use super::lut::{ToneLut, srgb_to_linear, white_balance_stops};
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
/// Detail is lost at the top when more than this share of the pixels is at [`LOST_LUMA`] or above; the darkening that
/// is allowed grows from nothing there to [`DARKEN_MOST`] at twice the share. Without it a photo is not darkened.
const LOST_LUMA: usize = 250;
const LOST_SHARE: f64 = 0.02;
/// In hundredths of an EV.
const DARKEN_MOST: f64 = 35.0;
/// A darkening leaves this point of the lights within [`TOP_SLACK`] of where it was, or at [`TOP_ENOUGH`].
const TOP_PER_MILLE: usize = 995;
const TOP_SLACK: i32 = 5;
const TOP_ENOUGH: i32 = 245;
/// The levels the median may lose to the highlights.
const MEDIAN_SLACK: i32 = 6;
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
const CLIP_PER_MILLE: usize = 3;
/// A level from which the values have made a pixel white ...
const CLIPPED_OUTPUT: u8 = 254;
/// ... unless it was this near white before: a lamp or a window must not keep a dark photo dark.
const NEARLY_WHITE: u8 = 250;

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
/// Tones from below the first level to above the second use the whole range, which needs no contrast. More of it is
/// added the more levels are unused, all of it from [`UNUSED_FULL`].
const RANGE_DARK: i32 = 10;
const RANGE_LIGHT: i32 = 240;
const UNUSED_FULL: i32 = 40;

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
/// Vibrance falls from its most at the first mean chroma to nothing at the second, the usual one. Saturation stays.
const PALE_CHROMA: f64 = 0.08;
const USUAL_CHROMA: f64 = 0.22;
const VIBRANCE_MOST: f64 = 12.0;
/// A muted scene (fog, overcast, dusk) has little chroma everywhere: nearly all pixels are below [`MUTED_FROM`], and
/// it gets at most [`MUTED_VIBRANCE`]. The limit rises to [`VIBRANCE_MOST`] over [`MUTED_OVER`].
const MUTED_VIBRANCE: f64 = 8.0;
const MUTED_FROM: f64 = 0.18;
const MUTED_OVER: f64 = 0.07;

/// A faded photo has all tones lifted (a black point from [`HAZE_DARKEST`]), its black and white points closer than
/// [`FADED_SPREAD`] and, unlike fog, detail everywhere: in this share of the square cells of side [`DETAIL_CELL`], 10 to
/// 90 % of the lumas are further apart than [`DETAIL_SPREAD`].
/// A wider picture has its contrast; this limit is chosen, not measured.
const FADED_SPREAD: i32 = 160;
const DETAIL_CELL: usize = 16;
const DETAIL_SPREAD: usize = 10;
const DETAIL_PERCENT: f64 = 60.0;
/// The darkening and the guards of a faded photo fade in from each of the three limits over these, so that one level or
/// one cell more does not change the picture at once.
const FADED_DARK_OVER: f64 = 6.0;
const FADED_SPREAD_OVER: f64 = 16.0;
const DETAIL_OVER: f64 = 20.0;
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
/// A small cast is often the mood of the scene: up to this angle half of the share is taken, all of it from
/// [`CAST_SMALL_OVER`] further.
const CAST_SMALL: f64 = 6.0;
const CAST_SMALL_OVER: f64 = 2.0;
/// The furthest the mean colour of the picture moves, in units of Lab a and b ...
const MOVE_MOST: f64 = 6.0;
/// ... unless the estimate is above this angle, fully this much further, and many edges agree with it: edges within
/// [`AGREE_ANGLE`] of its colour, from the first share of all edges, fully at this much above it.
const CAST_CLEAR: f64 = 12.0;
const CAST_CLEAR_OVER: f64 = 4.0;
const AGREE_ANGLE: f64 = 10.0;
const AGREE_FROM: f64 = 0.4;
const AGREE_OVER: f64 = 0.2;
/// A cast this strong is not limited, whatever the edges say; the limit fades out over the second value.
const CAST_STRONG: f64 = 16.0;
const CAST_STRONG_OVER: f64 = 2.0;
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

/// Skin-like pixels (BT.601, full range): red and blue difference in these ranges and a luma from
/// [`SKIN_LUMA_FROM`]. The weight of a pixel falls to 0 over [`SKIN_SOFT`] outside them.
const SKIN_RED: (f64, f64) = (135.0, 180.0);
const SKIN_BLUE: (f64, f64) = (80.0, 128.0);
const SKIN_LUMA_FROM: f64 = 25.0;
const SKIN_SOFT: f64 = 6.0;
/// The guard fades in over this share of the picture ...
const SKIN_SHARE_FROM: f64 = 0.02;
const SKIN_SHARE_OVER: f64 = 0.06;
/// ... and over this median Lab chroma of those pixels: nearly grey is not skin.
const SKIN_CHROMA_FROM: f64 = 6.0;
const SKIN_CHROMA_OVER: f64 = 4.0;
/// At most this many of them are measured, evenly spread.
const SKIN_MEASURED: usize = 2048;
/// A slider is taken back in full to hold a limit when it moves the mean of the measure by this much (in L or chroma),
/// and in proportion when by less: one that hardly matters must not join or leave on one level of the picture.
const SKIN_EFFECT_FULL: f64 = 0.5;
/// The balance is limited only as far as the colour of the skin-like pixels is their own: the median Lab chroma they
/// keep when the whole estimated light is divided out of them.
const SKIN_OWN_FROM: f64 = 1.0;
const SKIN_OWN_OVER: f64 = 2.0;
/// The most the balance turns their median hue, in degrees, and the part of their median chroma it leaves them.
const SKIN_HUE_TURN: f64 = 6.0;
const SKIN_CHROMA_KEPT: f64 = 0.85;
/// Skin with a hue this far outside [`SKIN_HUES`] is off itself: a balance that brings it nearer to [`SKIN_HUE`] is
/// not limited. Both conditions fade in over [`SKIN_OFF_OVER`] degrees.
const SKIN_HUES: (f64, f64) = (25.0, 75.0);
const SKIN_HUE: f64 = 50.0;
const SKIN_OFF_OVER: f64 = 5.0;
/// The most the tone values raise and lower their median L. A really dark photo, with a median luma below
/// [`SKIN_DARK_PICTURE`] and skin below [`SKIN_DARK_L`], may get [`SKIN_DARK_RISE`].
const SKIN_RISE: f64 = 6.0;
const SKIN_DARK_RISE: f64 = 12.0;
const SKIN_FALL: f64 = 2.0;
const SKIN_DARK_PICTURE: i32 = 45;
const SKIN_DARK_L: f64 = 40.0;
const SKIN_DARK_OVER: f64 = 5.0;
/// The most their median chroma rises, and the least part of the spread of their L (10th to 90th percentile) left.
const SKIN_CHROMA_GAIN: f64 = 1.1;
const SKIN_SPREAD_KEPT: f64 = 0.9;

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

/// One slider of an [`AutoTone`].
type Slider = fn(&mut AutoTone) -> &mut i32;

const EXPOSURE: Slider = |tone| &mut tone.exposure;
const CONTRAST: Slider = |tone| &mut tone.contrast;
const HIGHLIGHTS: Slider = |tone| &mut tone.highlights;
const SHADOWS: Slider = |tone| &mut tone.shadows;
const WHITES: Slider = |tone| &mut tone.whites;
const BLACKS: Slider = |tone| &mut tone.blacks;
const VIBRANCE: Slider = |tone| &mut tone.vibrance;
const SATURATION: Slider = |tone| &mut tone.saturation;
/// The sliders that change lightness.
const LIGHT_SLIDERS: [Slider; 6] = [EXPOSURE, CONTRAST, HIGHLIGHTS, SHADOWS, WHITES, BLACKS];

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
    let detail = if dark >= HAZE_DARKEST && light - dark < FADED_SPREAD && !high_key {
        sample.detail_percent()
    } else {
        0.0
    };
    let faded = detail >= DETAIL_PERCENT;
    // 0 at each limit of `faded`, so also for every picture that is not.
    let fadedness = ramp(f64::from(dark - HAZE_DARKEST), 0.0, FADED_DARK_OVER)
        * ramp(f64::from(FADED_SPREAD - (light - dark)), 0.0, FADED_SPREAD_OVER)
        * ramp(detail, DETAIL_PERCENT, DETAIL_OVER);
    let fog = !faded && light - dark < FOG_SPREAD;
    let scene = Scene {
        night,
        high_key,
        fog,
        haze: fog && dark >= HAZE_DARKEST,
        faded,
        darkening: (f64::from(WHITE_GROUND_LUMA - ground) / f64::from(WHITE_GROUND_RAMP)).clamp(0.0, 1.0),
        unused: (dark - RANGE_DARK).max(0) + (RANGE_LIGHT - light).max(0),
    };

    let computed = sample.exposure(night, high_key, scene.haze);
    let lost = ramp(before.share_from(LOST_LUMA), LOST_SHARE, LOST_SHARE);
    // Within 0..=35, so the cast is exact.
    let kept = computed.max(-((DARKEN_MOST * lost * scene.darkening).round() as i32));
    // A faded photo is darkened as its brightness asks: that is part of bringing its tones back. Between two values
    // within the exposure limits, so the cast is exact.
    let exposure = kept + (fadedness * f64::from(scene.soften(computed) - kept)).round() as i32;
    let mut tone = AutoTone { exposure, ..none };
    // The highlights are pulled first: they are measured without a darkening.
    let exposed = sample.levels(AutoTone {
        // Never further from 0 than `exposure`, so the cast is exact.
        exposure: if exposure < 0 {
            (fadedness * f64::from(exposure)).round() as i32
        } else {
            exposure
        },
        ..none
    });
    // Within 0..=80 and 0..=60, so the casts are exact.
    let keep = if high_key { HIGH_KEY_HIGHLIGHTS_SHARE } else { 1.0 };
    let highlights = -((ramp(exposed.share_from(LIGHT_LUMA), HIGHLIGHTS_FROM, HIGHLIGHTS_OVER) * HIGHLIGHTS_MOST * keep)
        .round() as i32);
    tone.highlights = scene.soften(highlights);
    let lift = if night { NIGHT_SHADOWS_SHARE } else { 1.0 };
    tone.shadows =
        (ramp(exposed.share_below(DARK_LUMA), SHADOWS_FROM, SHADOWS_OVER) * SHADOWS_MOST * lift).round() as i32;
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

    let mut full = sample.stretched(tone, &scene, allowed, cancel)?;
    // Judged after all the steps, since the whites bring back a part of what a darkening takes. A faded photo is let
    // off both limits; one that is only partly so gets that part of the way from the value that holds the limit to the
    // one wanted without it.
    let top_floor = (before.percentile(TOP_PER_MILLE) - TOP_SLACK).min(TOP_ENOUGH);
    let median_floor = before.percentile(500) - MEDIAN_SLACK;
    let wanted = tone;
    // The highlights answer for what they do without a darkening of the exposure, which has its own limit.
    let floors_held = |tried: AutoTone| {
        let own = AutoTone {
            exposure: tried.exposure.max(0),
            ..tried
        };
        sample.levels(tried).percentile(500) >= median_floor
            && sample.levels(own).percentile(TOP_PER_MILLE) >= top_floor
    };
    // Contrast, whites and blacks follow the other two values, so the result is judged again after each change. Every
    // round brings one of the two nearer to 0, which ends the loop.
    loop {
        let mut next = tone;
        let held_by = |highlights: i32| floors_held(AutoTone { highlights, ..full });
        if tone.highlights < 0 && !held_by(full.highlights) {
            let held = first(wanted.highlights, 0, held_by);
            next.highlights = part_way(held, wanted.highlights, fadedness).max(tone.highlights);
        }
        if tone.exposure < 0 && sample.levels(full).percentile(TOP_PER_MILLE) < top_floor {
            let highlights = next.highlights;
            let held = first(wanted.exposure, 0, |exposure| {
                let tried = AutoTone {
                    exposure,
                    highlights,
                    ..full
                };
                sample.levels(tried).percentile(TOP_PER_MILLE) >= top_floor
            });
            next.exposure = part_way(held, wanted.exposure, fadedness).max(tone.exposure);
        }
        if next == tone {
            break;
        }
        tone = next;
        full = sample.stretched(tone, &scene, allowed, cancel)?;
    }

    let chroma = sample.mean_chroma();
    if chroma >= GREY_CHROMA {
        let pale = ((USUAL_CHROMA - chroma) / (USUAL_CHROMA - PALE_CHROMA)).clamp(0.0, 1.0);
        let strongest = f64::from(sample.chroma_levels().percentile(950)) / 255.0;
        let varied = ((strongest - MUTED_FROM) / MUTED_OVER).clamp(0.0, 1.0);
        let most = MUTED_VIBRANCE + (VIBRANCE_MOST - MUTED_VIBRANCE) * varied;
        // Within 0..=12, so the cast is exact.
        full.vibrance = (pale * VIBRANCE_MOST).min(most).round() as i32;
    }
    sample.take_back(&mut full, allowed);
    check(cancel)?;
    if let Some(skin) = sample.skin() {
        full = skin.guard(full, &before);
        // The guard may have taken back whites that made up for the highlights.
        let held_by = |highlights: i32| floors_held(AutoTone { highlights, ..full });
        if full.highlights < 0 && !held_by(full.highlights) {
            let held = first(full.highlights, 0, held_by);
            full.highlights = part_way(held, full.highlights, fadedness);
        }
        // What was taken back may have let new pixels turn white.
        sample.take_back(&mut full, allowed);
        check(cancel)?;
    }
    Ok(full)
}

/// The white balance for `base` as `look` crops and turns it, from the colour of its edges (grey edge). `None` when
/// the picture has too few edges, or when their colour is too far from grey to be a cast. Zero values when there is
/// nothing to correct.
pub fn auto_balance(base: &PixelBuffer, look: &Look, cancel: &CancelToken) -> Result<Option<WhiteBalance>, LookError> {
    let sample = Sample::of(base, look, cancel)?;
    let edges = sample.edge_light();
    check(cancel)?;
    let found = edges.and_then(|edges| {
        let found = correction(&edges)?;
        Some(
            sample
                .skin()
                .map_or(found, |skin| skin.limit_balance(found, edges.colour)),
        )
    });
    check(cancel)?;
    Ok(found)
}

/// The sliders that take away the part of the cast that the edges show.
fn correction(edges: &EdgeLight) -> Option<WhiteBalance> {
    let colour = edges.colour;
    let [blue, _, red] = colour;
    let angle = angle_between(colour, [1.0; 3]);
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
    let warm_share = if warm {
        1.0 - ramp(angle, WARM_FULL, WARM_HALF - WARM_FULL) / 2.0
    } else {
        1.0
    };
    let mut share = CAST_SHARE * warm_share * (0.5 + 0.5 * ramp(angle, CAST_SMALL, CAST_SMALL_OVER));
    // 1 when the move of the mean colour is not limited.
    let free = (ramp(angle, CAST_CLEAR, CAST_CLEAR_OVER) * ramp(edges.agreement, AGREE_FROM, AGREE_OVER)).max(ramp(
        angle,
        CAST_STRONG,
        CAST_STRONG_OVER,
    ));
    if free < 1.0 {
        let before = mean_ab(
            &edges.copy,
            WhiteBalance {
                temperature: 0,
                tint: 0,
            },
        );
        let moved = |share: f64| {
            let after = mean_ab(&edges.copy, balance_of(colour, share));
            (after[0] - before[0]).hypot(after[1] - before[1])
        };
        let thousandths = first(0, 1000, |part| moved(share * f64::from(part + 1) / 1000.0) > MOVE_MOST);
        let limited = share * f64::from(thousandths) / 1000.0;
        share = limited + (share - limited) * free;
    }
    Some(balance_of(colour, share))
}

/// 0 up to `from`, 1 from `from + over`, straight between.
fn ramp(value: f64, from: f64, over: f64) -> f64 {
    ((value - from) / over).clamp(0.0, 1.0)
}

/// The slider value that lies the part `share`, `0..=1`, of the way from `from` to `to`.
fn part_way(from: i32, to: i32, share: f64) -> i32 {
    // Between two slider values, so the cast is exact.
    from + (share * f64::from(to - from)).round() as i32
}

/// The sliders for the part `share` of the light `colour`.
fn balance_of(colour: [f64; 3], share: f64) -> WhiteBalance {
    // The sliders are linear in the logarithms of the ratios, so the power takes that part of the unclamped values.
    let found = neutral_balance(colour.map(|value| value.powf(share)));
    WhiteBalance {
        temperature: found.temperature.clamp(-TEMPERATURE_MOST, TEMPERATURE_MOST),
        tint: found.tint.clamp(-TINT_MOST, TINT_MOST),
    }
}

/// The angle in degrees between two colours of linear light.
fn angle_between(one: [f64; 3], other: [f64; 3]) -> f64 {
    let dot = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
    (dot(one, other) / (dot(one, one) * dot(other, other)).sqrt())
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

/// CIE Lab (D65) of linear light, blue first.
fn lab([blue, green, red]: [f64; 3]) -> [f64; 3] {
    let curve = |value: f64| {
        if value > 216.0 / 24389.0 {
            value.cbrt()
        } else {
            (24389.0 / 27.0 * value + 16.0) / 116.0
        }
    };
    let x = curve((0.4124 * red + 0.3576 * green + 0.1805 * blue) / 0.9505);
    let y = curve(0.2126 * red + 0.7152 * green + 0.0722 * blue);
    let z = curve((0.0193 * red + 0.1192 * green + 0.9505 * blue) / 1.089);
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}

/// The mean a and b of CIE Lab (D65) over `copy`, pixels of linear light, blue first, under `balance`.
fn mean_ab(copy: &[Option<[f64; 3]>], balance: WhiteBalance) -> [f64; 2] {
    let gains = white_balance_stops(balance.temperature, balance.tint).map(f64::exp2);
    let mut sum = [0.0f64; 2];
    let mut count = 0u32;
    for pixel in copy.iter().flatten() {
        let [_, a, b] = lab(std::array::from_fn(|channel| {
            (pixel[channel] * gains[channel]).min(1.0)
        }));
        sum[0] += a;
        sum[1] += b;
        count += 1;
    }
    sum.map(|total| total / f64::from(count.max(1)))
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

/// How many pixels have each luma, or each value of another 8 bit measure.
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

/// What kind of picture is measured.
struct Scene {
    night: bool,
    high_key: bool,
    fog: bool,
    haze: bool,
    faded: bool,
    /// 1 below the ramp of a white ground, 0 from its level.
    darkening: f64,
    /// Levels of the range that no tone uses, below [`RANGE_DARK`] and above [`RANGE_LIGHT`].
    unused: i32,
}

impl Scene {
    /// `value` as far as a white ground lets it go down. Within the slider limits and only made smaller, so the cast is
    /// exact.
    fn soften(&self, value: i32) -> i32 {
        if value < 0 {
            (f64::from(value) * self.darkening).round() as i32
        } else {
            value
        }
    }
}

/// What the edges say about the light.
struct EdgeLight {
    /// Its colour in linear values, blue first, each above 0, with a geometric mean of 1.
    colour: [f64; 3],
    /// The share of the edges that have about that colour.
    agreement: f64,
    /// The picture they were found in: see [`Sample::linear_copy`].
    copy: Vec<Option<[f64; 3]>>,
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

    /// The percentage of the cells with fine detail: see [`DETAIL_CELL`]. Only cells that are whole and opaque count.
    fn detail_percent(&self) -> f64 {
        if self.width == 0 {
            return 0.0;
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
        if cells == 0 {
            0.0
        } else {
            (detailed * 100) as f64 / cells as f64
        }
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

    /// The colour of the light by grey edge: per channel the power mean of the gradient sizes. `None` when too few
    /// pixels have an edge, or a channel has none at all.
    fn edge_light(&self) -> Option<EdgeLight> {
        let (copy, clipped, width) = self.linear_copy();
        if width == 0 {
            return None;
        }
        let smooth = blur(&blur(&copy, width, true), width, false);
        let height = smooth.len() / width;
        // The blur and the gradient carry a clipped value this far.
        let spoiled = grown(&clipped, width, BLUR_REACH + 1);
        let mut sum = [0.0f64; 3];
        let mut edges = Vec::new();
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
                    edges.push(gradient);
                }
                for (total, size) in sum.iter_mut().zip(gradient) {
                    *total += size.powi(EDGE_POWER);
                }
            }
        }
        if edges.len() < EDGE_MIN_PIXELS || sum.iter().any(|&total| total <= 0.0) {
            return None;
        }
        let colour = sum.map(|total| total.powf(1.0 / f64::from(EDGE_POWER)));
        let mean = colour.iter().product::<f64>().cbrt();
        let colour = colour.map(|value| value / mean);
        let agreeing = edges
            .iter()
            .filter(|&&gradient| angle_between(gradient, colour) <= AGREE_ANGLE)
            .count();
        Some(EdgeLight {
            colour,
            agreement: agreeing as f64 / edges.len() as f64,
            copy,
        })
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

    /// The skin-like pixels, `None` when they are too few for the guard.
    fn skin(&self) -> Option<Skin> {
        let mut found: Vec<([u8; 3], f64)> = Vec::new();
        let mut total = 0.0;
        for &pixel in &self.pixels {
            let weight = skin_weight(pixel);
            if weight > 0.0 {
                total += weight;
                found.push((pixel, weight));
            }
        }
        let share = total / self.pixels.len().max(1) as f64;
        let weight = ramp(share, SKIN_SHARE_FROM, SKIN_SHARE_OVER);
        (weight > 0.0).then(|| Skin {
            pixels: found
                .iter()
                .copied()
                .step_by(found.len().div_ceil(SKIN_MEASURED).max(1))
                .collect(),
            weight,
            light: linear_levels(),
        })
    }

    /// The colour stage of `tone`.
    fn colour_table(tone: AutoTone) -> Option<ColorTable> {
        ColorTable::of(&DevelopTone {
            vibrance: tone.vibrance,
            saturation: tone.saturation,
            ..DevelopTone::default()
        })
    }

    /// The pixels that are not nearly white and get a white channel by `tone`, colour included: what a render shows.
    fn new_clips(&self, tone: AutoTone) -> usize {
        let table = Self::table(tone);
        let colour = Self::colour_table(tone);
        self.pixels
            .iter()
            .filter(|&&pixel| {
                if extremes(pixel).1 >= NEARLY_WHITE {
                    return false;
                }
                let [blue, green, red] = pixel;
                let toned = [
                    table.blue[usize::from(blue)],
                    table.green[usize::from(green)],
                    table.red[usize::from(red)],
                ];
                extremes(colour.as_ref().map_or(toned, |colour| colour.apply(toned))).1 >= CLIPPED_OUTPUT
            })
            .count()
    }

    /// Takes values back, one after the other, while more than `allowed` pixels become white.
    fn take_back(&self, tone: &mut AutoTone, allowed: usize) {
        let order: [fn(&mut AutoTone) -> &mut i32; 4] = [
            |tone| &mut tone.vibrance,
            |tone| &mut tone.whites,
            |tone| &mut tone.exposure,
            |tone| &mut tone.contrast,
        ];
        for value_of in order {
            if self.new_clips(*tone) <= allowed {
                return;
            }
            let start = *tone;
            let most = *value_of(tone);
            if most > 0 {
                *value_of(tone) = first(0, most, |value| {
                    let mut tried = start;
                    *value_of(&mut tried) = value + 1;
                    self.new_clips(tried) > allowed
                });
            }
        }
    }

    /// Step 2: `tone` with the contrast, the whites and the blacks that go with its exposure.
    fn stretched(
        &self,
        mut tone: AutoTone,
        scene: &Scene,
        allowed: usize,
        cancel: &CancelToken,
    ) -> Result<AutoTone, LookError> {
        let toned = self.levels(tone);
        let quartiles = toned.percentile(750) - toned.percentile(250);
        // Night and high key pictures have their quartiles close together on purpose.
        if !scene.night && !scene.high_key && quartiles > 0 && (quartiles - USUAL_QUARTILES).abs() > QUARTILES_SLACK {
            let mut wanted = (f64::from(USUAL_QUARTILES) / f64::from(quartiles) - 1.0) * CONTRAST_GAIN;
            if wanted > 0.0 {
                wanted *= (f64::from(scene.unused) / f64::from(UNUSED_FULL)).min(1.0);
            }
            let most = if scene.haze { HAZE_CONTRAST_MAX } else { CONTRAST_MAX };
            tone.contrast = wanted.clamp(CONTRAST_MIN, most).round() as i32;
        }
        tone.contrast = scene.soften(tone.contrast);
        if tone.contrast > 0 {
            tone.contrast = first(0, tone.contrast, |contrast| {
                self.new_clips(AutoTone {
                    contrast: contrast + 1,
                    ..tone
                }) > allowed
            });
        }
        check(cancel)?;

        let (whites_most, blacks_most, black_target) = if scene.faded {
            (FADED_WHITES_MOST, FADED_BLACKS_MOST, FADED_BLACK_TARGET)
        } else if scene.haze {
            (HAZE_POINTS_MOST, HAZE_POINTS_MOST, BLACK_TARGET)
        } else {
            (POINTS_MOST, POINTS_MOST, BLACK_TARGET)
        };
        self.set_whites(&mut tone, scene.fog, scene.night, whites_most, allowed);
        check(cancel)?;
        let blacks_target = if scene.fog {
            let at_rest = self.levels(tone).percentile(BLACK_PER_MILLE);
            at_rest + (black_target - at_rest) / 2
        } else {
            black_target
        };
        self.set_blacks(&mut tone, scene.night, scene.high_key, blacks_most, blacks_target);
        check(cancel)?;
        Ok(tone)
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

    /// How many pixels have each `max - min`.
    fn chroma_levels(&self) -> Levels {
        let mut counts = [0usize; 256];
        for &pixel in &self.pixels {
            let (low, high) = extremes(pixel);
            counts[usize::from(high - low)] += 1;
        }
        Levels {
            counts,
            total: self.pixels.len(),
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

/// The skin-like pixels of a sample and how much the guard counts for them.
struct Skin {
    /// Blue first, each with its weight.
    pixels: Vec<([u8; 3], f64)>,
    /// `0..=1`, above 0.
    weight: f64,
    /// [`linear_levels`].
    light: [f64; 256],
}

/// The median hue (in degrees, `-180..=180`) and chroma of the skin-like pixels.
struct SkinColour {
    hue: f64,
    chroma: f64,
}

/// One number of a Lab colour.
type Measure = fn([f64; 3]) -> f64;

const LIGHTNESS: Measure = |[l, _, _]| l;
const CHROMA: Measure = |[_, a, b]| a.hypot(b);
const HUE: Measure = |[_, a, b]| b.atan2(a).to_degrees();

impl Skin {
    /// `of` the Lab of each pixel after the tables and the colour stage, with its weight.
    fn values(&self, table: &ToneLut, colour: Option<&ColorTable>, of: Measure) -> Vec<(f64, f64)> {
        self.pixels
            .iter()
            .map(|&([blue, green, red], weight)| {
                let toned = [
                    table.blue[usize::from(blue)],
                    table.green[usize::from(green)],
                    table.red[usize::from(red)],
                ];
                let shown = colour.map_or(toned, |colour| colour.apply(toned));
                (of(lab(shown.map(|value| self.light[usize::from(value)]))), weight)
            })
            .collect()
    }

    fn toned(&self, tone: AutoTone, of: Measure) -> Vec<(f64, f64)> {
        self.values(&Sample::table(tone), Sample::colour_table(tone).as_ref(), of)
    }

    /// The median of `of` after `tone`: what the limits are set on.
    fn median(&self, tone: AutoTone, of: Measure) -> f64 {
        weighted_percentile(&mut self.toned(tone, of), 0.5)
    }

    /// The L between the 10th and the 90th percentile after `tone`.
    fn spread(&self, tone: AutoTone) -> f64 {
        let mut lightness = self.toned(tone, LIGHTNESS);
        weighted_percentile(&mut lightness, 0.9) - weighted_percentile(&mut lightness, 0.1)
    }

    /// The mean of `of` after `tone`. Unlike a median of 8 bit values it moves evenly with the picture and the sliders.
    fn mean(&self, tone: AutoTone, of: Measure) -> f64 {
        weighted_mean(&self.toned(tone, of))
    }

    /// The mean distance of L from its mean after `tone`: the even counterpart of [`Skin::spread`].
    fn scatter(&self, tone: AutoTone) -> f64 {
        let mut lightness = self.toned(tone, LIGHTNESS);
        let mean = weighted_mean(&lightness);
        for (value, _) in &mut lightness {
            *value = (*value - mean).abs();
        }
        weighted_mean(&lightness)
    }

    fn balanced(&self, balance: WhiteBalance) -> SkinColour {
        let table = ToneLut::from_recipe(&ToneRecipe {
            temperature: balance.temperature,
            tint: balance.tint,
            ..ToneRecipe::default()
        });
        SkinColour {
            hue: weighted_percentile(&mut self.values(&table, None, HUE), 0.5),
            chroma: weighted_percentile(&mut self.values(&table, None, CHROMA), 0.5),
        }
    }

    /// The weight of the guard with the median chroma of the unchanged pixels counted in.
    fn weight_for(&self, chroma: f64) -> f64 {
        self.weight * ramp(chroma, SKIN_CHROMA_FROM, SKIN_CHROMA_OVER)
    }

    /// `tone` with a positive `slider` lowered until the chroma of the skin is at most `most`, but not so far that its
    /// lightness falls below `floor`. A cut that hardly changes the chroma is made only in part.
    fn lower_for_colour(&self, tone: AutoTone, slider: Slider, most: f64, floor: f64) -> AutoTone {
        let mut out = tone;
        let value = *slider(&mut out);
        if value <= 0 || self.median(tone, CHROMA) <= most {
            return tone;
        }
        let at = |to: i32| {
            let mut tried = tone;
            *slider(&mut tried) = to;
            tried
        };
        let coloured = first(0, value, |to| self.median(at(to + 1), CHROMA) > most);
        let lowest = first(0, value, |to| self.median(at(to), LIGHTNESS) >= floor);
        let gain = self.mean(tone, CHROMA) - self.mean(at(lowest), CHROMA);
        *slider(&mut out) = part_way(value, coloured.max(lowest), ramp(gain, 0.0, SKIN_EFFECT_FULL));
        out
    }

    /// `tone` taken back towards 0 until the skin keeps its depth, lightness and colour. `picture` holds the lumas of
    /// the unchanged picture.
    fn guard(&self, tone: AutoTone, picture: &Levels) -> AutoTone {
        let unchanged = AutoTone::default();
        let before_lightness = self.median(unchanged, LIGHTNESS);
        let before_chroma = self.median(unchanged, CHROMA);
        let weight = self.weight_for(before_chroma);
        if weight <= 0.0 {
            return tone;
        }
        let lightness = |tone: AutoTone| self.median(tone, LIGHTNESS);
        let lighter = |tone: AutoTone| self.mean(tone, LIGHTNESS);
        let chroma = |tone: AutoTone| self.median(tone, CHROMA);
        let richer = |tone: AutoTone| self.mean(tone, CHROMA);

        // Depth: what flattens goes back together.
        let mut flattening: Vec<Slider> = Vec::new();
        if tone.contrast < 0 {
            flattening.push(CONTRAST);
        }
        if tone.shadows > 0 {
            flattening.push(SHADOWS);
        }
        if tone.highlights < 0 {
            flattening.push(HIGHLIGHTS);
        }
        let mut held = hold(
            tone,
            &flattening,
            -SKIN_SPREAD_KEPT * self.spread(unchanged),
            |tone| -self.spread(tone),
            |tone| -self.scatter(tone),
        );

        let dark = ramp(
            f64::from(SKIN_DARK_PICTURE - picture.percentile(500)),
            0.0,
            SKIN_DARK_OVER,
        ) * ramp(SKIN_DARK_L - before_lightness, 0.0, SKIN_DARK_OVER);
        let rise = SKIN_RISE + (SKIN_DARK_RISE - SKIN_RISE) * dark;
        held = hold(held, &LIGHT_SLIDERS, before_lightness + rise, lightness, lighter);

        // A brighter colour has more chroma by itself. Darker skin is allowed what the usual rise brings, or it could
        // not get as much light as light skin, and a dark photo is let off the whole of its rise.
        let usual = (before_lightness + SKIN_RISE + 16.0) / (before_lightness + 16.0);
        let allowed = |tone: AutoTone| {
            let brighter = (lightness(tone) + 16.0) / (before_lightness + 16.0) - 1.0;
            before_chroma * (SKIN_CHROMA_GAIN * (1.0 + dark * brighter.max(0.0))).max(usual)
        };
        let most = allowed(held);
        let floor = before_lightness - SKIN_FALL;
        held = hold(held, &[VIBRANCE], most, chroma, richer);
        held = self.lower_for_colour(held, EXPOSURE, most, floor);
        held = hold(
            held,
            &[CONTRAST, HIGHLIGHTS, SHADOWS, WHITES, BLACKS],
            most,
            chroma,
            richer,
        );
        // The chroma holds take back darkening values too, which may have brought more light than allowed.
        held = hold(held, &LIGHT_SLIDERS, before_lightness + rise, lightness, lighter);
        held = self.lower_for_colour(held, EXPOSURE, most, floor);
        // Nothing above may leave the skin darker.
        held = hold(
            held,
            &LIGHT_SLIDERS,
            -floor,
            |tone| -lightness(tone),
            |tone| -lighter(tone),
        );
        // Which may have brought colour back with the light.
        held = hold(held, &[VIBRANCE], most, chroma, richer);
        held = self.lower_for_colour(held, WHITES, most, floor);

        // A hold moves only the sliders that change its measure one at a time, so blacks or contrast that lower the
        // colour only together with the exposure stay. All of them go towards 0 together as a last step: at 0 every
        // limit holds. `most` may rest on a rise that was taken back since, so the light there is now counts.
        let excess = chroma(held) - allowed(held);
        if excess > 0.0 {
            let scaled = |thousandths: i32| {
                let mut out = held;
                for of in LIGHT_SLIDERS.into_iter().chain([VIBRANCE]) {
                    let slot = of(&mut out);
                    // No further from 0 than before, so the cast is exact.
                    *slot = (f64::from(*slot) * f64::from(thousandths) / 1000.0).round() as i32;
                }
                out
            };
            let holds = |tone: AutoTone| {
                chroma(tone) <= allowed(tone) && (floor..=before_lightness + rise).contains(&lightness(tone))
            };
            let mut cut = scaled(first(0, 1000, |part| !holds(scaled(part + 1))));
            // An excess that hardly matters is cut only in part, or one level of the picture would move it all.
            let share = ramp(excess, 0.0, SKIN_EFFECT_FULL);
            for of in LIGHT_SLIDERS.into_iter().chain([VIBRANCE]) {
                let to = *of(&mut cut);
                let slot = of(&mut held);
                *slot = part_way(*slot, to, share);
            }
        }

        let mut out = tone;
        for of in LIGHT_SLIDERS.into_iter().chain([VIBRANCE, SATURATION]) {
            let to = *of(&mut held);
            let slot = of(&mut out);
            *slot = part_way(*slot, to, weight);
        }
        out
    }

    /// `found` scaled towards zero until the skin keeps its hue and colour. `light` is the colour of the light the
    /// edges gave, blue first.
    fn limit_balance(&self, found: WhiteBalance, light: [f64; 3]) -> WhiteBalance {
        let before = self.balanced(WhiteBalance {
            temperature: 0,
            tint: 0,
        });
        let mut own: Vec<(f64, f64)> = self
            .pixels
            .iter()
            .map(|&(pixel, weight)| {
                let [_, a, b] = lab(std::array::from_fn(|channel| {
                    self.light[usize::from(pixel[channel])] / light[channel]
                }));
                (a.hypot(b), weight)
            })
            .collect();
        let weight =
            self.weight_for(before.chroma) * ramp(weighted_percentile(&mut own, 0.5), SKIN_OWN_FROM, SKIN_OWN_OVER);
        if weight <= 0.0 {
            return found;
        }
        // A part of a slider value is no further from 0 than it, so the casts are exact.
        let scaled = |share: f64| WhiteBalance {
            temperature: (f64::from(found.temperature) * share).round() as i32,
            tint: (f64::from(found.tint) * share).round() as i32,
        };
        let breaks = |stats: &SkinColour| {
            let turn = ((stats.hue - before.hue + 180.0).rem_euclid(360.0) - 180.0).abs();
            turn > SKIN_HUE_TURN || stats.chroma < SKIN_CHROMA_KEPT * before.chroma
        };
        let full = self.balanced(found);
        let thousandths = if breaks(&full) {
            first(0, 1000, |part| {
                breaks(&self.balanced(scaled(f64::from(part + 1) / 1000.0)))
            })
        } else {
            1000
        };
        let limited = f64::from(thousandths) / 1000.0;
        let off = ramp(
            (SKIN_HUES.0 - before.hue).max(before.hue - SKIN_HUES.1),
            0.0,
            SKIN_OFF_OVER,
        );
        let closer = ramp(
            (before.hue - SKIN_HUE).abs() - (full.hue - SKIN_HUE).abs(),
            0.0,
            SKIN_OFF_OVER,
        );
        let part = limited + (1.0 - limited) * off * closer;
        scaled(1.0 - weight * (1.0 - part))
    }
}

/// How skin-like a pixel is, `0..=1`, blue first.
fn skin_weight(pixel: [u8; 3]) -> f64 {
    let [blue, green, red] = pixel.map(f64::from);
    let luma = 0.299 * red + 0.587 * green + 0.114 * blue;
    let blue_difference = 128.0 - 0.168_736 * red - 0.331_264 * green + 0.5 * blue;
    let red_difference = 128.0 + 0.5 * red - 0.418_688 * green - 0.081_312 * blue;
    let within = |value: f64, (low, high): (f64, f64)| {
        ramp(value, low - SKIN_SOFT, SKIN_SOFT).min(ramp(-value, -high - SKIN_SOFT, SKIN_SOFT))
    };
    within(red_difference, SKIN_RED)
        .min(within(blue_difference, SKIN_BLUE))
        .min(ramp(luma, SKIN_LUMA_FROM - SKIN_SOFT, SKIN_SOFT))
}

/// The smallest value that at least the part `share` of the weights does not exceed, 0 for no values. Sorts `values`,
/// each a value and its weight.
fn weighted_percentile(values: &mut [(f64, f64)], share: f64) -> f64 {
    values.sort_unstable_by(|one, other| one.0.total_cmp(&other.0));
    let rank = share * values.iter().map(|&(_, weight)| weight).sum::<f64>();
    let mut seen = 0.0;
    for &(value, weight) in values.iter() {
        seen += weight;
        if seen >= rank {
            return value;
        }
    }
    values.last().map_or(0.0, |&(value, _)| value)
}

/// The mean of `values`, each a value and its weight, 0 for no values.
fn weighted_mean(values: &[(f64, f64)]) -> f64 {
    let (sum, total) = values.iter().fold((0.0, 0.0), |(sum, total), &(value, weight)| {
        (sum + value * weight, total + weight)
    });
    if total > 0.0 { sum / total } else { 0.0 }
}

/// `tone` with those of `sliders` that raise `measure` scaled towards 0 together, only as far as brings it to `most`,
/// or all the way when that is not enough. How much a slider raises it is told by `effect`, which must change evenly: a
/// slider takes part in proportion up to [`SKIN_EFFECT_FULL`].
fn hold(
    tone: AutoTone,
    sliders: &[Slider],
    most: f64,
    measure: impl Fn(AutoTone) -> f64,
    effect: impl Fn(AutoTone) -> f64,
) -> AutoTone {
    if measure(tone) <= most {
        return tone;
    }
    let here = effect(tone);
    let raising: Vec<(Slider, f64)> = sliders
        .iter()
        .filter_map(|&of| {
            let mut without = tone;
            *of(&mut without) = 0;
            if without == tone {
                return None;
            }
            let part = ramp(here - effect(without), 0.0, SKIN_EFFECT_FULL);
            (part > 0.0).then_some((of, part))
        })
        .collect();
    let scaled = |thousandths: i32| {
        let taken = 1.0 - f64::from(thousandths) / 1000.0;
        let mut out = tone;
        for &(of, part) in &raising {
            let slot = of(&mut out);
            // No further from 0 than before, so the cast is exact.
            *slot = (f64::from(*slot) * (1.0 - part * taken)).round() as i32;
        }
        out
    };
    let kept = first(0, 1000, |part| measure(scaled(part + 1)) > most);
    scaled(kept)
}
