//! The per-channel lookup tables of a [`ToneRecipe`] (Rust-only, `docs/LIGHTROOM-PLAN.md` E2).
//!
//! Every adjustment acts on one channel at a time, so a table of 256 entries per channel is exact. For an input value `v`:
//! sRGB to linear; multiply by `2^exposure` and by the white balance gain of the channel; linear to sRGB, giving `s`, not
//! yet clipped. With `t = |value| / 100`, `D(s) = s - 2t s^3 (1 - s)` and `W(s) = s + t s^4 / 4` (a zero value skips its
//! step):
//!
//! 1. Highlights below 0: what a positive exposure pushed over white is compressed back under it. Then `s` is clipped to
//!    `0..=1`.
//! 2. Shadows: up `1 - D(1 - s)`, down `1 - D^-1(1 - s)`.
//! 3. Highlights: down `D(s)`, up `D^-1(s)`.
//! 4. Blacks: down `1 - W(1 - s)`, up `1 - W^-1(1 - s)`; clip.
//! 5. Whites: up `W(s)`, down `W^-1(s)`; clip.
//! 6. Contrast `(s - 0.5) * (1 + contrast / 100) + 0.5`; clip.
//! 7. The tone curve of all channels: the spline through its free points ([`point_curve_samples`]) when there are some,
//!    else the older curve ([`curve_points`]). Then the curve of the channel; clip, round.
//!
//! Steps 1 to 6 are non-decreasing and so is the older curve, so without free points a table is monotonic; free points may
//! fall. Up and down of a slider use one function and its exact inverse, so they are equally strong.
//!
//! White balance gains: red `2^(temperature / 100 * 0.5)`, blue `2^(-temperature / 100 * 0.5)`, green
//! `2^(-tint / 100 * 0.3)`. They are a visual scale for a quick edit, not a colour temperature in Kelvin.

use super::{
    CURVE_UNIT, ColorMix, Detail, DevelopTone, Grading, Grain, PointCurve, Presence, SLIDER_LIMIT, ToneRecipe, Vignette,
};

/// EV of red (and the opposite of blue) at `temperature = 100`.
const TEMPERATURE_EV: f64 = 0.5;

/// EV of green (negated) at `tint = 100`.
const TINT_EV: f64 = 0.3;

/// Halvings of `0..=1` that find an inverse: far below a level of an 8-bit table.
const BISECTIONS: u32 = 40;

/// The furthest a tone curve value of 100 moves its point.
const CURVE_REACH: f64 = 0.12;

/// One 256-entry table per channel, in memory order of a BGRA pixel: blue, green, red.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToneLut {
    pub blue: [u8; 256],
    pub green: [u8; 256],
    pub red: [u8; 256],
}

impl ToneLut {
    /// The table that changes nothing.
    pub fn identity() -> Self {
        let table = identity_table();
        Self {
            blue: table,
            green: table,
            red: table,
        }
    }

    /// The tables of `recipe` (clamped first).
    pub fn from_recipe(recipe: &ToneRecipe) -> Self {
        Self::from_look(recipe, &DevelopTone::default())
    }

    /// The tables of a whole tone: `tone` and the light and curve values of `develop` (both clamped first). Vibrance and
    /// saturation are not per channel and are left to [`super::color::ColorTable`].
    pub fn from_look(tone: &ToneRecipe, develop: &DevelopTone) -> Self {
        if tone.clamped().is_neutral() && per_channel(develop).is_neutral() {
            return Self::identity();
        }
        let ([blue, green, red], shape) = look_curves(tone, develop);
        Self {
            blue: channel_table(blue, &shape, 0),
            green: channel_table(green, &shape, 1),
            red: channel_table(red, &shape, 2),
        }
    }

    /// Every table maps each value to itself.
    pub fn is_identity(&self) -> bool {
        let table = identity_table();
        self.blue == table && self.green == table && self.red == table
    }
}

/// The values of `develop` that act on one channel at a time, clamped.
fn per_channel(develop: &DevelopTone) -> DevelopTone {
    DevelopTone {
        vibrance: 0,
        saturation: 0,
        mix: ColorMix::default(),
        grading: Grading::default(),
        detail: Detail::default(),
        vignette: Vignette::default(),
        presence: Presence::default(),
        grain: Grain::default(),
        calibration: Default::default(),
        ..develop.clamped()
    }
}

/// The curves of a whole tone (clamped first): the total gain in EV of blue, green and red, and what they share.
pub(super) fn look_curves(tone: &ToneRecipe, develop: &DevelopTone) -> ([f64; 3], Shape) {
    let tone = tone.clamped();
    let light = per_channel(develop);
    let exposure = f64::from(tone.exposure) / 100.0;
    let stops = white_balance_stops(tone.temperature, tone.tint).map(|balance| exposure + balance);
    let curves = light.curves.as_deref();
    let shape = Shape {
        white: linear_to_srgb(exposure.exp2()).max(1.0),
        slope: 1.0 + f64::from(tone.contrast) / 100.0,
        curve: (light.curve != [0; 3]).then(|| Curve::through(light.curve)),
        all: curves.and_then(|curves| Spline::through(&curves.all)),
        channels: curves.map_or([None, None, None], |curves| {
            [&curves.blue, &curves.green, &curves.red].map(Spline::through)
        }),
        light,
    };
    (stops, shape)
}

/// The tone curve as the tables and the graph use it: the output, `0..=1`, at the input level of each index. `curve` moves
/// the outputs at 25, 50 and 75 % of the input.
pub fn curve_points(curve: [i32; 3]) -> [f32; 256] {
    let curve = Curve::through(curve);
    let mut points = [0.0f32; 256];
    for (slot, level) in points.iter_mut().zip(0..=u8::MAX) {
        // The value is in 0..=1: only precision is lost.
        *slot = curve.at(f64::from(level) / 255.0) as f32;
    }
    points
}

/// The curve of free points as the tables use it: the output, `0..=1`, at the input level of each index.
pub fn point_curve_samples(curve: &PointCurve) -> [f32; 256] {
    let spline = Spline::through(&curve.normalized());
    let mut points = [0.0f32; 256];
    for (slot, level) in points.iter_mut().zip(0..=u8::MAX) {
        let input = f64::from(level) / 255.0;
        // The value is in 0..=1: only precision is lost.
        *slot = spline.as_ref().map_or(input, |spline| spline.at(input)) as f32;
    }
    points
}

/// A point of a [`Spline`] with its slope.
#[derive(PartialEq)]
struct Knot {
    x: f64,
    y: f64,
    slope: f64,
}

/// A monotone cubic Hermite spline through free points (Fritsch and Butland): between two points it stays between their
/// outputs. The end slopes are the end secants; before the first point and after the last one the output is flat.
#[derive(PartialEq)]
struct Spline {
    knots: Vec<Knot>,
}

impl Spline {
    /// `None` for fewer than two points, which is the identity. `points` is normalized: its inputs rise.
    fn through(points: &PointCurve) -> Option<Self> {
        let unit = f64::from(CURVE_UNIT);
        let at: Vec<(f64, f64)> = points
            .0
            .iter()
            .map(|&(x, y)| (f64::from(x) / unit, f64::from(y) / unit))
            .collect();
        if at.len() < 2 {
            return None;
        }
        // The width and the secant of each interval.
        let spans: Vec<(f64, f64)> = at
            .windows(2)
            .map(|pair| {
                let width = pair[1].0 - pair[0].0;
                (width, (pair[1].1 - pair[0].1) / width)
            })
            .collect();
        let knots = at
            .iter()
            .enumerate()
            .map(|(index, &(x, y))| {
                let before = index.checked_sub(1).and_then(|before| spans.get(before));
                let slope = match (before, spans.get(index)) {
                    (Some(&(left, falls)), Some(&(right, rises))) => {
                        if falls * rises <= 0.0 {
                            0.0
                        } else {
                            let first = 2.0 * right + left;
                            let second = right + 2.0 * left;
                            (first + second) / (first / falls + second / rises)
                        }
                    }
                    (Some(&(_, secant)), None) | (None, Some(&(_, secant))) => secant,
                    (None, None) => 1.0,
                };
                Knot { x, y, slope }
            })
            .collect();
        Some(Self { knots })
    }

    /// The output at `input` (`0..=1`).
    fn at(&self, input: f64) -> f64 {
        let after = self.knots.partition_point(|knot| knot.x <= input);
        let before = after.checked_sub(1).and_then(|before| self.knots.get(before));
        let value = match (before, self.knots.get(after)) {
            (Some(from), Some(to)) => {
                let width = to.x - from.x;
                let u = (input - from.x) / width;
                let (u2, u3) = (u * u, u * u * u);
                (2.0 * u3 - 3.0 * u2 + 1.0) * from.y
                    + (u3 - 2.0 * u2 + u) * width * from.slope
                    + (-2.0 * u3 + 3.0 * u2) * to.y
                    + (u3 - u2) * width * to.slope
            }
            (Some(end), None) | (None, Some(end)) => end.y,
            (None, None) => input,
        };
        value.clamp(0.0, 1.0)
    }
}

/// A monotonic cubic Hermite spline through five points a quarter apart, with harmonic-mean slopes.
struct Curve {
    values: [f64; 5],
    slopes: [f64; 5],
}

impl Curve {
    const STEP: f64 = 0.25;

    fn through(curve: [i32; 3]) -> Self {
        let [low, middle, high] = curve.map(|value| f64::from(value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT)) / 100.0);
        let values = [
            0.0,
            0.25 + CURVE_REACH * low,
            0.5 + CURVE_REACH * middle,
            0.75 + CURVE_REACH * high,
            1.0,
        ];
        // Every secant is positive: two points move towards each other by at most 0.24 of the 0.25 between them.
        let secant = |from: usize| (values[from + 1] - values[from]) / Self::STEP;
        let mean = |left: f64, right: f64| 2.0 * left * right / (left + right);
        let [first, second, third, fourth] = [secant(0), secant(1), secant(2), secant(3)];
        Self {
            values,
            slopes: [
                first,
                mean(first, second),
                mean(second, third),
                mean(third, fourth),
                fourth,
            ],
        }
    }

    /// The output at `input` (`0..=1`).
    fn at(&self, input: f64) -> f64 {
        let place = input / Self::STEP;
        // `place` is in 0..=4; the last point belongs to the last interval.
        let from = (place as usize).min(3);
        let u = place - from as f64;
        let (u2, u3) = (u * u, u * u * u);
        let value = (2.0 * u3 - 3.0 * u2 + 1.0) * self.values[from]
            + (u3 - 2.0 * u2 + u) * Self::STEP * self.slopes[from]
            + (-2.0 * u3 + 3.0 * u2) * self.values[from + 1]
            + (u3 - u2) * Self::STEP * self.slopes[from + 1];
        value.clamp(0.0, 1.0)
    }
}

/// The white balance gains of the module text in EV, in the order blue, green, red.
pub(super) fn white_balance_stops(temperature: i32, tint: i32) -> [f64; 3] {
    let warm = f64::from(temperature) / 100.0 * TEMPERATURE_EV;
    let tint = f64::from(tint) / 100.0 * TINT_EV;
    [-warm, -tint, warm]
}

/// What the three channels of one look share.
pub(super) struct Shape {
    /// The encoded value that the exposure alone gives white, at least 1.
    white: f64,
    slope: f64,
    light: DevelopTone,
    curve: Option<Curve>,
    /// The free points of all channels; they take the place of `curve`.
    all: Option<Spline>,
    /// The curve of each channel: blue, green, red.
    channels: [Option<Spline>; 3],
}

impl Shape {
    /// Only the highlights slider, `-100..=100`; `white` is the largest encoded value the input reaches, at least 1.
    pub(super) fn highlights_only(white: f64, highlights: i32) -> Self {
        Self {
            white,
            slope: 1.0,
            light: DevelopTone {
                highlights,
                ..DevelopTone::default()
            },
            curve: None,
            all: None,
            channels: [None, None, None],
        }
    }

    /// The channels `a` and `b` (as [`curve_value`] counts them) have the same curve of their own.
    pub(super) fn same_channel_curve(&self, a: usize, b: usize) -> bool {
        self.channels.get(a) == self.channels.get(b)
    }

    /// Steps 1 to 7 of the module text without the curve of the channel, for the encoded and unclipped value `encoded`.
    pub(super) fn tone(&self, encoded: f64) -> f64 {
        let DevelopTone {
            highlights,
            shadows,
            whites,
            blacks,
            ..
        } = self.light;
        let strength = |value: i32| f64::from(value.abs()) / 100.0;

        let mut s = encoded;
        if highlights < 0 && s > 0.5 {
            // Takes `white - 0.5` above the middle back to 0.5 above it at full strength.
            let reach = 2.0 - 1.0 / (self.white - 0.5);
            let over = s - 0.5;
            s = 0.5 + over / (1.0 + reach * strength(highlights) * over);
        }
        s = s.clamp(0.0, 1.0);

        if shadows != 0 {
            let t = strength(shadows);
            s = if shadows > 0 {
                1.0 - darken(1.0 - s, t)
            } else {
                1.0 - inverse(darken, 1.0 - s, t)
            };
        }
        if highlights != 0 {
            let t = strength(highlights);
            s = if highlights < 0 {
                darken(s, t)
            } else {
                inverse(darken, s, t)
            };
        }
        if blacks != 0 {
            let t = strength(blacks);
            s = if blacks < 0 {
                1.0 - brighten(1.0 - s, t)
            } else {
                1.0 - inverse(brighten, 1.0 - s, t)
            };
            s = s.clamp(0.0, 1.0);
        }
        if whites != 0 {
            let t = strength(whites);
            s = if whites > 0 {
                brighten(s, t)
            } else {
                inverse(brighten, s, t)
            };
            s = s.clamp(0.0, 1.0);
        }
        s = ((s - 0.5) * self.slope + 0.5).clamp(0.0, 1.0);
        if let Some(all) = &self.all {
            return all.at(s);
        }
        self.curve.as_ref().map_or(s, |curve| curve.at(s))
    }
}

/// `D` of the module text: `0` and `1` stay, what lies between goes down.
pub(super) fn darken(s: f64, t: f64) -> f64 {
    s - 2.0 * t * s * s * s * (1.0 - s)
}

/// `W` of the module text: `0` stays, the rest goes up, `1` to above 1.
pub(super) fn brighten(s: f64, t: f64) -> f64 {
    s + t * s * s * s * s / 4.0
}

/// The `x` in `0..=1` with `rising(x, t) = y`, by bisection. `rising` rises on `0..=1` and reaches every `y` there.
pub(super) fn inverse(rising: fn(f64, f64) -> f64, y: f64, t: f64) -> f64 {
    let (mut low, mut high) = (0.0f64, 1.0f64);
    for _ in 0..BISECTIONS {
        let middle = (low + high) / 2.0;
        if rising(middle, t) < y {
            low = middle;
        } else {
            high = middle;
        }
    }
    (low + high) / 2.0
}

fn identity_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    for (slot, value) in table.iter_mut().zip(0..=u8::MAX) {
        *slot = value;
    }
    table
}

/// `stops` is the total gain in EV for `channel` (exposure plus white balance); 0 is blue, 1 green, 2 red.
fn channel_table(stops: f64, shape: &Shape, channel: usize) -> [u8; 256] {
    let gain = stops.exp2();
    let mut table = [0u8; 256];
    for (slot, input) in table.iter_mut().zip(0..=u8::MAX) {
        // The toned value is in 0..=1, so the rounded value is in 0..=255 and the conversion cannot truncate.
        *slot = (curve_value(shape, channel, gain, f64::from(input) / 255.0) * 255.0).round() as u8;
    }
    table
}

/// The toned value, `0..=1`, of the encoded value `input` (1 is white, more is allowed) of `channel` (as
/// [`channel_table`] counts them) under the linear gain `gain`.
pub(super) fn curve_value(shape: &Shape, channel: usize, gain: f64, input: f64) -> f64 {
    let linear = srgb_to_linear(input) * gain;
    // Only the compression of step 1 has a use for what lies above white. Clipping first otherwise keeps the old
    // tables bit for bit.
    let encoded = if shape.light.highlights < 0 {
        linear_to_srgb(linear)
    } else {
        linear_to_srgb(linear.clamp(0.0, 1.0))
    };
    let toned = shape.tone(encoded);
    let own = shape.channels.get(channel).and_then(Option::as_ref);
    own.map_or(toned, |curve| curve.at(toned))
}

pub(super) fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn linear_to_srgb(value: f64) -> f64 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::{DevelopTone, Grading, per_channel};

    // The tables come out as identity either way, so only the shortcut itself shows that they are not computed.
    #[test]
    fn grading_alone_leaves_nothing_for_the_tables() {
        let develop = DevelopTone {
            grading: Grading {
                saturation: [50, 0, 0, 0],
                ..Grading::default()
            },
            ..DevelopTone::default()
        };

        assert!(per_channel(&develop).is_neutral());
    }
}
