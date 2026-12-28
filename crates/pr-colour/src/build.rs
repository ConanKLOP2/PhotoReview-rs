//! The display tables. Little CMS runs without its precalculated shortcuts, so every point of a table is the exact
//! conversion.

use lcms2::{CIExyY, Flags, GlobalContext, Intent, PixelFormat, Pod, Profile, Transform, Zeroable};
use pr_core::settings::colour_settings::RenderingIntent;
use pr_imaging::display_lut::DisplayLut;

use crate::ColourError;
use crate::profiles::{self, ColourSpace};

const POINTS: usize = 33;
/// The warning has a finer cube, as the border of the gamut is a hard edge.
const WARNING_POINTS: usize = 65;
/// A colour that comes back further than this (CIE 1976) from the proof target is outside its gamut.
const GAMUT_LIMIT: f64 = 5.0;
/// Marks a colour the proof target cannot reproduce.
pub const WARNING_RGB: [u8; 3] = [255, 0, 255];
/// The white of the profile connection space.
const D50: CIExyY = CIExyY {
    x: 0.3457,
    y: 0.3585,
    Y: 1.0,
};

/// What a soft proof simulates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofSpec {
    /// The ICC profile of the target: printer, paper or another screen.
    pub profile: Vec<u8>,
    pub intent: RenderingIntent,
    pub black_point: bool,
    pub simulate_paper: bool,
    pub warn_gamut: bool,
}

/// The inputs of a cube of `points` per axis, red changing fastest.
fn cube(points: usize) -> Vec<[u16; 3]> {
    let last = points - 1;
    let level = |index: usize| ((index * usize::from(u16::MAX) + last / 2) / last) as u16;
    let mut inputs = Vec::with_capacity(points * points * points);
    for b in 0..points {
        for g in 0..points {
            for r in 0..points {
                inputs.push([level(r), level(g), level(b)]);
            }
        }
    }
    inputs
}

/// The exact conversion, with or without black point compensation.
fn flags(black_point: bool) -> Flags {
    if black_point {
        Flags::NO_OPTIMIZE | Flags::BLACKPOINT_COMPENSATION
    } else {
        Flags::NO_OPTIMIZE
    }
}

/// `pixels` of the profile `from` as pixels of the profile `to`.
fn convert<I: Copy + Pod, O: Copy + Pod + Zeroable>(
    (from, from_format): (&Profile, PixelFormat),
    (to, to_format): (&Profile, PixelFormat),
    intent: Intent,
    flags: Flags,
    pixels: &[I],
) -> Result<Vec<O>, ColourError> {
    let transform = Transform::<I, O>::new_flags(from, from_format, to, to_format, intent, flags)
        .map_err(|_| ColourError::Transform)?;
    let mut converted = vec![O::zeroed(); pixels.len()];
    transform.transform_pixels(pixels, &mut converted);
    Ok(converted)
}

fn monitor_profile(data: &[u8]) -> Result<Profile, ColourError> {
    let opened = profiles::open(data)?;
    if opened.space != ColourSpace::Rgb {
        return Err(ColourError::WrongSpace);
    }
    Ok(opened.profile)
}

/// Whether every point keeps its colour, to one level.
fn is_identity(points: usize, outputs: &[[u8; 3]]) -> bool {
    cube(points).iter().zip(outputs).all(|(input, output)| {
        input.iter().zip(output).all(|(&wanted, &value)| {
            let wanted = (u32::from(wanted) * 255 + u32::from(u16::MAX) / 2) / u32::from(u16::MAX);
            wanted.abs_diff(u32::from(value)) <= 1
        })
    })
}

/// The table from sRGB to the monitor. `None` when there is no monitor profile or it is sRGB itself.
///
/// # Errors
/// When the monitor profile cannot be used.
pub fn build_screen(monitor: Option<&[u8]>) -> Result<Option<DisplayLut>, ColourError> {
    let Some(data) = monitor else {
        return Ok(None);
    };
    let monitor = monitor_profile(data)?;
    let srgb = Profile::new_srgb();
    let outputs: Vec<[u8; 3]> = convert(
        (&srgb, PixelFormat::RGB_16),
        (&monitor, PixelFormat::RGB_8),
        Intent::RelativeColorimetric,
        flags(true),
        &cube(POINTS),
    )?;
    if is_identity(POINTS, &outputs) {
        return Ok(None);
    }
    DisplayLut::from_rgb(POINTS, &outputs)
        .map(Some)
        .ok_or(ColourError::Transform)
}

/// The table of a soft proof: sRGB to the target with the chosen intent, then to the monitor (to sRGB without a
/// monitor profile), absolute colorimetric when the paper is simulated.
///
/// # Errors
/// When the target or the monitor profile cannot be used.
pub fn build_proof(spec: &ProofSpec, monitor: Option<&[u8]>) -> Result<DisplayLut, ColourError> {
    let target = profiles::open(&spec.profile)?;
    let monitor = match monitor {
        Some(data) => monitor_profile(data)?,
        None => Profile::new_srgb(),
    };
    let points = if spec.warn_gamut { WARNING_POINTS } else { POINTS };
    let outputs = match target.space {
        ColourSpace::Rgb => proof::<[u16; 3]>(spec, (&target.profile, PixelFormat::RGB_16), &monitor, points),
        ColourSpace::Cmyk => proof::<[u16; 4]>(spec, (&target.profile, PixelFormat::CMYK_16), &monitor, points),
        ColourSpace::Grey => proof::<u16>(spec, (&target.profile, PixelFormat::GRAY_16), &monitor, points),
    }?;
    DisplayLut::from_rgb(points, &outputs).ok_or(ColourError::Transform)
}

/// The outputs of a proof whose target has pixels of the type `D`.
fn proof<D: Copy + Pod + Zeroable>(
    spec: &ProofSpec,
    target: (&Profile, PixelFormat),
    monitor: &Profile,
    points: usize,
) -> Result<Vec<[u8; 3]>, ColourError> {
    let srgb = Profile::new_srgb();
    let source = (&srgb, PixelFormat::RGB_16);
    let inputs = cube(points);
    let intent = match spec.intent {
        RenderingIntent::Perceptual => Intent::Perceptual,
        RenderingIntent::Relative => Intent::RelativeColorimetric,
        RenderingIntent::Saturation => Intent::Saturation,
        RenderingIntent::Absolute => Intent::AbsoluteColorimetric,
    };
    let device: Vec<D> = convert(source, target, intent, flags(spec.black_point), &inputs)?;
    let (show_intent, show_flags) = if spec.simulate_paper {
        (Intent::AbsoluteColorimetric, flags(false))
    } else {
        (Intent::RelativeColorimetric, flags(true))
    };
    let mut outputs: Vec<[u8; 3]> = convert(target, (monitor, PixelFormat::RGB_8), show_intent, show_flags, &device)?;
    if spec.warn_gamut {
        // The gamut belongs to the target, whatever the intent: measured colorimetrically. Little CMS's own alarm
        // interpolates a coarse table and also marks colours on the border of a gamut that holds them.
        let lab = Profile::new_lab4_context(GlobalContext::new(), &D50).map_err(|_| ColourError::Transform)?;
        let lab = (&lab, PixelFormat::Lab_DBL);
        let relative = Intent::RelativeColorimetric;
        // With black point compensation the proof keeps the shadows apart above the target's black, so both legs
        // compensate and that black alone is no difference. Little CMS takes the black of the Lab profile as zero.
        let compensate = flags(spec.black_point);
        let device: Vec<D> = convert(source, target, relative, compensate, &inputs)?;
        let back: Vec<[f64; 3]> = convert(target, lab, relative, compensate, &device)?;
        let wanted: Vec<[f64; 3]> = convert(source, lab, relative, flags(false), &inputs)?;
        for ((output, back), wanted) in outputs.iter_mut().zip(&back).zip(&wanted) {
            let distance: f64 = back.iter().zip(wanted).map(|(a, b)| (a - b) * (a - b)).sum();
            if distance.sqrt() > GAMUT_LIMIT {
                *output = WARNING_RGB;
            }
        }
    }
    Ok(outputs)
}
