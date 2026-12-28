//! The calibration of one lens for one photo, as factors over the radius.
//!
//! Every radius of a [`LensProfile`] is a distance from the centre of the whole upright photo, as a share of half its
//! diagonal, so turning the photo or reducing it changes nothing.
//!
//! Units of the calibration radius: distortion and lateral colour count half of the shorter side of the calibration
//! frame as 1, vignetting half of its diagonal. With `Cc` and `A` the crop factor and aspect ratio of the
//! calibration and `Cp` the camera's crop factor, a photo radius `r` is therefore `r sqrt(1 + A^2) Cc / Cp` in the
//! first and `r Cc / Cp` in the second. The photo's own aspect ratio does not enter; a picture the camera cut to
//! another ratio than its sensor's is treated as a full frame. The optical centre is the centre of the photo.
//!
//! Between two focal lengths the parameters are interpolated linearly in the focal length (two different models are
//! blended at equal radius). A focal length up to [`FOCAL_TOLERANCE`] outside the calibrated range counts as its end,
//! anything further is not corrected. Vignetting is interpolated in turn over the focal length, `1 / f-number` and
//! `1 / distance`, and takes the nearest calibrated aperture and distance outside their ranges; without a distance it
//! takes [`FAR_DISTANCE`], without an aperture there is no vignetting correction.
//!
//! The formulas are those of the Lensfun manual (`group__Lens`, `corrections`), checked on 2026-12-26: distortion and
//! lateral colour lead from the corrected radius to the one in the taken picture, lateral colour is measured in the
//! distorted picture, and the vignetting polynomial is the loss of light. The manual does not say how values between two
//! calibrations are found, so the interpolation here is a choice of its own and may differ a little from other programs.
//! The optical `center` (no shipped lens has one) and `real-focal` are not read.

use super::database::{Falloff, Lens};
use super::matching::PhotoLens;

/// How far outside the calibrated focal lengths a photo may be, as a share of the end it is beyond.
pub const FOCAL_TOLERANCE: f64 = 0.02;

/// The subject distance, in metres, of a photo that records none.
pub const FAR_DISTANCE: f64 = 1000.0;

/// The largest radius looked at: twice the corner.
pub const RADIUS_LIMIT: f64 = 2.0;

/// The most that vignetting multiplies or divides the light by.
const MAX_GAIN: f64 = 8.0;

const SCAN_STEPS: u32 = 2000;
const BISECTIONS: u32 = 60;
const BORDER_SAMPLES: u32 = 64;

/// The correction of one photo. A part the lens has no calibration for changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LensProfile {
    /// `c0 + c1 r + .. + c4 r^4`.
    distortion: Option<[f64; 5]>,
    /// Red and blue: `c0 + c1 r + c2 r^2`.
    colour: Option<([f64; 3], [f64; 3])>,
    /// `k1`, `k2`, `k3` of `1 + k1 r^2 + k2 r^4 + k3 r^6`.
    falloff: Option<[f64; 3]>,
}

impl LensProfile {
    /// Takes from `other` the parts that this profile lacks.
    pub(super) fn fill_from(&mut self, other: Self) {
        self.distortion = self.distortion.or(other.distortion);
        self.colour = self.colour.or(other.colour);
        self.falloff = self.falloff.or(other.falloff);
    }

    /// The same profile without its corner light: only what moves pixels.
    #[must_use]
    pub fn without_vignetting(self) -> Self {
        Self { falloff: None, ..self }
    }

    pub fn has_distortion(&self) -> bool {
        self.distortion.is_some()
    }

    pub fn has_colour_edges(&self) -> bool {
        self.colour.is_some()
    }

    pub fn has_vignetting(&self) -> bool {
        self.falloff.is_some()
    }

    /// The radius of the captured photo over the radius `r` of the corrected one.
    pub fn distortion(&self, r: f64) -> f64 {
        self.distortion.map_or(1.0, |factor| polynomial(&factor, r))
    }

    /// The radius of red over the radius `r` of green, both in the captured photo.
    pub fn red(&self, r: f64) -> f64 {
        self.colour.map_or(1.0, |(red, _)| polynomial(&red, r))
    }

    /// As [`LensProfile::red`].
    pub fn blue(&self, r: f64) -> f64 {
        self.colour.map_or(1.0, |(_, blue)| polynomial(&blue, r))
    }

    /// What the linear light at the radius `r` of the captured photo is multiplied by.
    pub fn gain(&self, r: f64) -> f64 {
        self.falloff.map_or(1.0, |[k1, k2, k3]| {
            let square = r * r;
            let light = 1.0 + square * (k1 + square * (k2 + square * k3));
            1.0 / light.clamp(1.0 / MAX_GAIN, MAX_GAIN)
        })
    }

    /// Up to this radius of the corrected photo a larger radius is a larger radius of the captured one; at most
    /// [`RADIUS_LIMIT`].
    pub fn monotone_limit(&self) -> f64 {
        let Some(factor) = self.distortion else {
            return RADIUS_LIMIT;
        };
        // The derivative of `r factor(r)`.
        let [c0, c1, c2, c3, c4] = factor;
        let slope = [c0, 2.0 * c1, 3.0 * c2, 4.0 * c3, 5.0 * c4];
        let step = RADIUS_LIMIT / f64::from(SCAN_STEPS);
        let Some(turned) = (1..=SCAN_STEPS)
            .map(|index| f64::from(index) * step)
            .find(|&r| polynomial(&slope, r) <= 0.0)
        else {
            return RADIUS_LIMIT;
        };
        largest(turned - step, turned, |r| polynomial(&slope, r) > 0.0)
    }

    /// The zoom that keeps a `width` x `height` photo filled: the corrected position `p` from the centre is taken at
    /// `s p distortion(s |p|)`, red and blue further by their factors, and `s` is the largest for which no point of
    /// the frame's border leaves the captured frame.
    pub fn fill(&self, width: i32, height: i32) -> f64 {
        if width <= 0 || height <= 0 || (self.distortion.is_none() && self.colour.is_none()) {
            return 1.0;
        }
        let (width, height) = (f64::from(width), f64::from(height));
        // The border's points lie between the middle of a long side and a corner.
        let nearest = width.min(height) / width.hypot(height);
        let limit = self.monotone_limit();
        (0..=BORDER_SAMPLES)
            .map(|index| {
                let rho = nearest + (1.0 - nearest) * f64::from(index) / f64::from(BORDER_SAMPLES);
                largest(0.0, (limit / rho).min(RADIUS_LIMIT), |s| {
                    let captured = s * rho * self.distortion(s * rho);
                    let outermost = self.red(captured).max(self.blue(captured)).max(1.0);
                    captured * outermost <= rho
                })
            })
            .fold(RADIUS_LIMIT, f64::min)
    }
}

impl Lens {
    /// This entry's calibration for `photo` taken by a camera of crop factor `camera_crop`; `None` when it has nothing
    /// for it. Whether the entry may be used for that camera and lens type at all is for
    /// [`LensDatabase::answer`](super::LensDatabase::answer) to say.
    pub fn profile(&self, camera_crop: f64, photo: &PhotoLens<'_>) -> Option<LensProfile> {
        let lens = self;
        let positive = |value: f64| value.is_finite() && value > 0.0;
        let focal = photo.focal_length.filter(|&value| positive(value)).or_else(|| {
            // A lens calibrated at one focal length needs none from the photo.
            match lens.calibrated_focals().as_slice() {
                [only] => Some(*only),
                _ => None,
            }
        })?;
        if !positive(camera_crop) {
            return None;
        }
        let relative = lens.crop_factor() / camera_crop;
        let scale = relative * f64::from(lens.aspect).hypot(1.0);
        let in_range = |focals: &mut dyn Iterator<Item = f32>| {
            let first = f64::from(focals.next()?);
            let last = focals.last().map_or(first, f64::from);
            let calibrated = first * (1.0 - FOCAL_TOLERANCE)..=last * (1.0 + FOCAL_TOLERANCE);
            calibrated.contains(&focal).then_some(())
        };

        let distortion = in_range(&mut lens.distortion.iter().map(|entry| entry.focal)).map(|()| {
            let points: Vec<(f64, [f64; 5])> = (lens.distortion.iter())
                .map(|entry| (f64::from(entry.focal), entry.factor.map(f64::from)))
                .collect();
            scaled(between(points, focal), scale)
        });
        let colour = in_range(&mut lens.colour.iter().map(|entry| entry.focal)).map(|()| {
            let points = |pick_red: bool| -> Vec<(f64, [f64; 3])> {
                (lens.colour.iter())
                    .map(|entry| {
                        let factor = if pick_red { entry.red } else { entry.blue };
                        (f64::from(entry.focal), factor.map(f64::from))
                    })
                    .collect()
            };
            (
                scaled(between(points(true), focal), scale),
                scaled(between(points(false), focal), scale),
            )
        });
        let aperture = photo.aperture.filter(|&value| positive(value));
        let distance = photo.distance.filter(|&value| positive(value)).unwrap_or(FAR_DISTANCE);
        let falloff = aperture.and_then(|aperture| {
            in_range(&mut lens.falloff.iter().map(|entry| entry.focal))?;
            let [k1, k2, k3] = falloff_at(&lens.falloff, focal, aperture, distance);
            let square = relative * relative;
            Some([k1 * square, k2 * square * square, k3 * square * square * square])
        });

        // A factor that is not positive at the centre is no lens.
        let distortion = distortion.filter(|factor| factor[0] > 0.0);
        let colour = colour.filter(|(red, blue)| red[0] > 0.0 && blue[0] > 0.0);
        (distortion.is_some() || colour.is_some() || falloff.is_some()).then_some(LensProfile {
            distortion,
            colour,
            falloff,
        })
    }
}

/// The largest value of `low..=high` for which `holds`, which is true up to some value and false above it.
fn largest(mut low: f64, mut high: f64, holds: impl Fn(f64) -> bool) -> f64 {
    if holds(high) {
        return high;
    }
    for _ in 0..BISECTIONS {
        let middle = (low + high) / 2.0;
        if holds(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// `c0 + c1 r + c2 r^2 + ..`.
fn polynomial(coefficients: &[f64], r: f64) -> f64 {
    coefficients.iter().rev().fold(0.0, |sum, &c| sum * r + c)
}

/// The coefficients of `factor(scale r)`.
fn scaled<const N: usize>(mut coefficients: [f64; N], scale: f64) -> [f64; N] {
    let mut power = 1.0;
    for c in &mut coefficients {
        *c *= power;
        power *= scale;
    }
    coefficients
}

/// The values at `at`, linear between the neighbouring points and those of the end outside them. Of points at the same
/// place the first counts; no points give zeros.
fn between<const N: usize>(mut points: Vec<(f64, [f64; N])>, at: f64) -> [f64; N] {
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    points.dedup_by(|later, first| later.0 == first.0);
    let above = points.partition_point(|point| point.0 < at);
    let Some(&(high, high_values)) = points.get(above).or_else(|| points.last()) else {
        return [0.0; N];
    };
    let Some(&(low, low_values)) = above.checked_sub(1).and_then(|below| points.get(below)) else {
        return high_values;
    };
    if above == points.len() || high <= low {
        return high_values;
    }
    let share = (at - low) / (high - low);
    std::array::from_fn(|index| low_values[index] + (high_values[index] - low_values[index]) * share)
}

/// `k1..k3` of `entries`, which are not empty and sorted by focal length, aperture and distance.
fn falloff_at(entries: &[Falloff], focal: f64, aperture: f64, distance: f64) -> [f64; 3] {
    let per_focal: Vec<(f64, [f64; 3])> = entries
        .chunk_by(|a, b| a.focal == b.focal)
        .map(|of_focal| {
            let per_aperture: Vec<(f64, [f64; 3])> = of_focal
                .chunk_by(|a, b| a.aperture == b.aperture)
                .filter_map(|of_aperture| {
                    let first = of_aperture.first()?;
                    let per_distance = of_aperture
                        .iter()
                        .map(|entry| (1.0 / f64::from(entry.distance), entry.k.map(f64::from)))
                        .collect();
                    Some((1.0 / f64::from(first.aperture), between(per_distance, 1.0 / distance)))
                })
                .collect();
            let at = of_focal.first().map_or(focal, |entry| f64::from(entry.focal));
            (at, between(per_aperture, 1.0 / aperture))
        })
        .collect();
    between(per_focal, focal)
}
