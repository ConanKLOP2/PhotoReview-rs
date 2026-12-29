//! What a local adjustment knows about the surroundings of each pixel (Rust-only: no C# counterpart). The luma of the whole
//! upright picture is area-averaged to a small plane, and a self-guided filter over that plane gives two more, `a` and `b`,
//! so that `a * Y + b` is the picture around a pixel with its strong edges kept. [`super::presence`] pushes a pixel away
//! from or towards that base.
//!
//! Haze removal ([`Haze`]) follows the dark channel method of He, Sun and Tang ("Single image haze removal using dark
//! channel prior"): a small colour copy of the picture gives the colour of the air light and how much of the scene comes
//! through at each place, smoothed by the guided filter of the same authors. Surface detail ([`TextureBand`]) is the
//! difference of two blurs of the luma, a band of fine structure.
//!
//! The result depends on the pixels only, never on the number of threads.

use std::fmt;
use std::sync::{Mutex, PoisonError};

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelLayout};

use super::render::{for_each_band, unpremultiply, worker_count};
use super::wide::{NO_FRACTION, RUN_PIXELS};

/// Long side of the planes; a smaller picture is analysed at its own size.
pub const PLANE_LONG_SIDE: usize = 1024;

/// Filter radius in samples when the long side is [`PLANE_LONG_SIDE`]; it shrinks with the plane, to 1 at least.
const RADIUS: usize = 20;

/// Edge threshold of the filter: a variance of 0.01 of the whole range, in levels squared.
const EPSILON: f64 = 0.01 * 255.0 * 255.0;

/// Fixed-point one of the stored `a` (0..1) and `b` (levels).
const A_SCALE: u16 = u16::MAX;
const B_SCALE: u16 = 256;

/// Long side of the planes of haze removal; a smaller picture is analysed at its own size.
const HAZE_LONG_SIDE: usize = 512;

/// A line at an edge whose samples never exceed this in any channel is a frame around the picture, such as the black bars
/// of a letterboxed thumbnail.
const FRAME_LEVEL: u8 = 6;

/// Most samples by which the two bars of a frame differ in width.
const BAR_SKEW: usize = 2;

/// Share of the haze that the transmission accounts for: a little is left, so that distance still reads.
const HAZE_SHARE: f32 = 0.95;

/// The least air light of a channel, of white: a dark picture does not count as lit by dark haze.
const AIR_FLOOR: f32 = 0.5;

/// Edge threshold of the guided filter of the transmission, for values in 0..1.
const HAZE_EPSILON: f64 = 0.001;

/// Surface detail is left out of a picture whose long side is shorter.
pub const TEXTURE_MIN_LONG_SIDE: i32 = 312;

/// The two blurs of the texture band, as shares of the long side.
const FINE_SIGMA: f64 = 0.000_25;
const COARSE_SIGMA: f64 = 0.001_6;

/// Rows of the texture band made in one piece.
const BAND_ROWS: usize = 128;

/// Most threads of the texture band: each needs three strips of the picture's width.
const MAX_BAND_THREADS: usize = 6;

/// Fixed-point one of the weights of a box filter.
const ONE: u64 = 1 << 16;

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Why there is no analysis, or no picture from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisError {
    /// The system refused the memory.
    Memory,
    Canceled,
    /// The picture was disposed.
    Disposed,
}

impl fmt::Display for AnalysisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Memory => "not enough memory to analyse the picture",
            Self::Canceled => "the analysis was canceled",
            Self::Disposed => "the picture was disposed",
        })
    }
}

impl std::error::Error for AnalysisError {}

/// Luma of an opaque sRGB pixel, the weights of the saturation slider.
pub fn luma(blue: u8, green: u8, red: u8) -> u8 {
    let sum = 54 * u32::from(red) + 183 * u32::from(green) + 19 * u32::from(blue) + 128;
    u8::try_from(sum >> 8).unwrap_or(u8::MAX)
}

/// The positions of a run of pixels in the analysed picture, as [`Analysis::coefficients`] takes them.
pub(super) struct PlaneRun {
    x: [f32; RUN_PIXELS],
    y: [f32; RUN_PIXELS],
    count: usize,
    /// Every pixel has the `y` of the first one.
    level: bool,
}

impl PlaneRun {
    /// `x` and `y` are equally long, [`RUN_PIXELS`] at most.
    pub(super) fn of(x: &[f64], y: &[f64]) -> Self {
        let mut run = Self {
            x: [0.0; RUN_PIXELS],
            y: [0.0; RUN_PIXELS],
            count: x.len(),
            level: true,
        };
        for (to, &from) in run.x.iter_mut().zip(x) {
            *to = from as f32;
        }
        for (to, &from) in run.y.iter_mut().zip(y) {
            *to = from as f32;
        }
        run.level = run.y[..run.count].iter().all(|&y| y == run.y[0]);
        run
    }

    /// The column and row of the first pixel when the run is a piece of a row, each pixel a whole one.
    fn whole_pixels(&self) -> Option<(usize, usize)> {
        let (x, y) = (self.x[0], self.y[0]);
        let next = |(&x, index): (&f32, u8)| f64::from(x) == f64::from(self.x[0]) + f64::from(index);
        let whole = self.level
            && x >= 0.0
            && y >= 0.0
            && x.fract() == 0.0
            && y.fract() == 0.0
            && self.x[..self.count].iter().zip(0..).all(next);
        whole.then_some((x as usize, y as usize))
    }
}

/// What [`between`] gives for each pixel of a run.
struct Between {
    low: [u16; RUN_PIXELS],
    high: [u16; RUN_PIXELS],
    weight: [f32; RUN_PIXELS],
}

impl Between {
    /// `at` turns a position into one on a line of `samples`, [`PLANE_LONG_SIDE`] at most.
    #[inline]
    fn of(positions: &[f32], samples: usize, at: impl Fn(f32) -> f32) -> Self {
        let mut out = Self {
            low: [0; RUN_PIXELS],
            high: [0; RUN_PIXELS],
            weight: [0.0; RUN_PIXELS],
        };
        let last = samples.saturating_sub(1) as f32;
        let to = out.low.iter_mut().zip(&mut out.high).zip(&mut out.weight);
        for (((low, high), weight), &position) in to.zip(positions) {
            let at = at(position).clamp(0.0, last);
            let nearest = (at + NO_FRACTION) - NO_FRACTION;
            let whole = if nearest > at { nearest - 1.0 } else { nearest };
            // Casts would keep the loop from using the vector units.
            *low = (whole + NO_FRACTION).to_bits() as u16;
            *high = ((whole + 1.0).min(last) + NO_FRACTION).to_bits() as u16;
            *weight = at - whole;
        }
        out
    }

    #[inline]
    fn get(&self, index: usize) -> (usize, usize, f32) {
        (
            usize::from(self.low[index]),
            usize::from(self.high[index]),
            self.weight[index],
        )
    }
}

/// [`bilinear`] of each pixel of a run, from `plane` with rows of `width`; `across` and `down` turn the positions of the
/// picture into those of the plane, as wide and high as `size` says.
#[inline]
fn bilinear_run<T: Copy>(
    plane: &[[T; 2]],
    (width, height): (usize, usize),
    run: &PlaneRun,
    across: impl Fn(f32) -> f32,
    down: impl Fn(f32) -> f32,
    out: &mut [[f32; 2]],
) where
    f32: From<T>,
{
    let sample = |at: usize| plane[at].map(f32::from);
    let across = Between::of(&run.x[..run.count], width, across);
    if run.level {
        let down = Between::of(&run.y[..1], height, down).get(0);
        for (index, out) in out.iter_mut().enumerate().take(run.count) {
            *out = bilinear(width, across.get(index), down, sample);
        }
    } else {
        let down = Between::of(&run.y[..run.count], height, down);
        for (index, out) in out.iter_mut().enumerate().take(run.count) {
            *out = bilinear(width, across.get(index), down.get(index), sample);
        }
    }
}

/// The filtered planes of one picture, 4 bytes a sample.
#[derive(Debug, Clone)]
pub struct Analysis {
    width: usize,
    height: usize,
    source_width: i32,
    source_height: i32,
    /// `a` and `b` of every sample.
    pairs: Vec<[u16; 2]>,
}

impl Analysis {
    /// Analyses `src`, which must be the whole upright picture (never a crop), with the colour of `Pbgra32` pixels
    /// un-premultiplied and a fully transparent pixel taken as black. `cancel` is asked between the passes.
    pub fn of(src: &PixelBuffer, cancel: &CancelToken) -> Result<Self, AnalysisError> {
        let source = Source::of(src)?;
        check(cancel)?;
        let (width, height) = plane_dimensions(source.width, source.height);
        let radius = ((RADIUS * width.max(height) + PLANE_LONG_SIDE / 2) / PLANE_LONG_SIDE).max(1);
        let samples = width * height;

        let lumas = luma_plane(&source, width, height, cancel)?;
        let mut raw_a = zeroed::<u16>(samples)?;
        let mut raw_b = zeroed::<u16>(samples)?;
        let value = |i: usize| {
            let y = u64::from(lumas[i]);
            [y, y * y]
        };
        for_each_window(width, height, radius, value, |i, [sum, squares], count| {
            // Never negative: both terms are exact integers.
            let variance = (count * squares - sum * sum) as f64 / (count * count) as f64;
            let a = variance / (variance + EPSILON);
            let b = (1.0 - a) * (sum as f64 / count as f64);
            // Both are in range: `a` is below 1 and `b` at most 255.
            raw_a[i] = (a * f64::from(A_SCALE) + 0.5) as u16;
            raw_b[i] = (b * f64::from(B_SCALE) + 0.5) as u16;
        });
        check(cancel)?;

        let mut pairs = zeroed::<[u16; 2]>(samples)?;
        let value = |i: usize| [u64::from(raw_a[i]), u64::from(raw_b[i])];
        for_each_window(width, height, radius, value, |i, sums, count| {
            pairs[i] = sums.map(|sum| u16::try_from((sum + count / 2) / count).unwrap_or(u16::MAX));
        });
        check(cancel)?;

        Ok(Self {
            width,
            height,
            source_width: src.width(),
            source_height: src.height(),
            pairs,
        })
    }

    /// Width and height of the planes.
    pub fn plane_size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Width and height of the picture that was analysed.
    pub fn source_size(&self) -> (i32, i32) {
        (self.source_width, self.source_height)
    }

    /// Bytes held by the planes.
    pub fn byte_size(&self) -> usize {
        self.pairs.len() * size_of::<[u16; 2]>()
    }

    /// `a` (0..1) and `b` (levels) at pixel `(x, y)` of the analysed picture, `(0.0, 0.0)` being its first pixel. Read
    /// between the four nearest samples; a position outside is moved to the edge.
    pub(super) fn coefficients(&self, x: f32, y: f32) -> [f32; 2] {
        let across = between(plane_position(x, self.width, self.source_width), self.width);
        let down = between(plane_position(y, self.height, self.source_height), self.height);
        let sample = |at: usize| self.pairs[at].map(f32::from);
        Self::scaled(bilinear(self.width, across, down, sample))
    }

    /// [`Analysis::coefficients`] of a run.
    pub(super) fn coefficient_run(&self, run: &PlaneRun, out: &mut [[f32; 2]]) {
        let across = |x: f32| plane_position(x, self.width, self.source_width);
        let down = |y: f32| plane_position(y, self.height, self.source_height);
        bilinear_run(&self.pairs, (self.width, self.height), run, across, down, out);
        for pair in out {
            *pair = Self::scaled(*pair);
        }
    }

    #[inline]
    fn scaled([a, b]: [f32; 2]) -> [f32; 2] {
        [a / f32::from(A_SCALE), b / f32::from(B_SCALE)]
    }
}

/// The position on a line of `samples` over a side of `pixels` of the pixel position `at`; both count from the middle of
/// their first element.
#[inline]
fn plane_position(at: f32, samples: usize, pixels: i32) -> f32 {
    (at + 0.5) * samples as f32 / pixels as f32 - 0.5
}

/// What haze removal needs of one picture: the colour of the air light and the transmission of the scene.
#[derive(Debug, Clone)]
pub struct Haze {
    /// Of the whole plane.
    plane: (usize, usize),
    /// The part inside a black frame, the only part analysed: its first sample and its size.
    start: (usize, usize),
    inside: (usize, usize),
    source_width: i32,
    source_height: i32,
    /// Blue, green, red, `AIR_FLOOR..=1`.
    air: [f32; 3],
    /// The transmission is `a * Y + b`, with `Y` in 0..1; `a` and `b` of every sample of the part inside the frame.
    pairs: Vec<[f32; 2]>,
}

impl Haze {
    /// Analyses `src` as [`Analysis::of`] does.
    pub fn of(src: &PixelBuffer, cancel: &CancelToken) -> Result<Self, AnalysisError> {
        let source = Source::of(src)?;
        check(cancel)?;
        let (width, height) = plane_dimensions_within(source.width, source.height, HAZE_LONG_SIDE);
        let layout = source.layout;
        let averaged = value_planes(&source, width, height, cancel, |pixel| {
            std::array::from_fn::<u8, 3, _>(|channel| pixel_channel(layout, pixel, channel))
        })?;
        let mut colours = [
            zeroed::<u8>(width * height)?,
            zeroed::<u8>(width * height)?,
            zeroed::<u8>(width * height)?,
        ];
        for (channel, plane) in colours.iter_mut().enumerate() {
            for (to, from) in plane.iter_mut().zip(&averaged) {
                *to = from[channel];
            }
        }
        drop(averaged);
        // The window of the dark channel grows with the plane: 8 samples each way at the full long side.
        let patch = ((8 * width.max(height) + HAZE_LONG_SIDE / 2) / HAZE_LONG_SIDE).max(1);

        let (left, top, across, down) = inside_frame(&colours, width, height);
        let samples = across * down;
        let mut inner = [zeroed::<u8>(samples)?, zeroed::<u8>(samples)?, zeroed::<u8>(samples)?];
        for (to, from) in inner.iter_mut().zip(&colours) {
            for (row, line) in to.chunks_exact_mut(across).enumerate() {
                line.copy_from_slice(&from[(top + row) * width + left..][..across]);
            }
        }

        let mut least = zeroed::<u8>(samples)?;
        for (i, least) in least.iter_mut().enumerate() {
            *least = inner[0][i].min(inner[1][i]).min(inner[2][i]);
        }
        let dark = min_filter(&least, across, down, patch)?;
        let air = air_light(&inner, &dark);
        check(cancel)?;

        let mut hazy = zeroed::<f32>(samples)?;
        for (i, hazy) in hazy.iter_mut().enumerate() {
            let share = |c: usize| f32::from(inner[c][i]) / 255.0 / air[c];
            *hazy = share(0).min(share(1)).min(share(2)).min(1.0);
        }
        let hazy = min_filter(&hazy, across, down, patch)?;

        let mut guide = zeroed::<f64>(samples)?;
        for (i, guide) in guide.iter_mut().enumerate() {
            *guide = f64::from(luma(inner[0][i], inner[1][i], inner[2][i])) / 255.0;
        }
        let mut raw = zeroed::<f64>(samples)?;
        for (raw, &hazy) in raw.iter_mut().zip(&hazy) {
            *raw = f64::from(1.0 - HAZE_SHARE * hazy);
        }
        check(cancel)?;
        let (a, b) = guided_coefficients(&guide, &raw, across, down, 4 * patch)?;
        let mut pairs = zeroed::<[f32; 2]>(samples)?;
        for ((pair, a), b) in pairs.iter_mut().zip(a).zip(b) {
            *pair = [a, b];
        }
        check(cancel)?;

        Ok(Self {
            plane: (width, height),
            start: (left, top),
            inside: (across, down),
            source_width: src.width(),
            source_height: src.height(),
            air,
            pairs,
        })
    }

    /// The colour of the air light, blue first, `0.5..=1` of white.
    pub fn air(&self) -> [f32; 3] {
        self.air
    }

    /// Bytes held by the planes.
    pub fn byte_size(&self) -> usize {
        self.pairs.len() * size_of::<[f32; 2]>()
    }

    /// How much of the scene comes through, `0..=1`, at pixel `(x, y)` of the analysed picture whose [`luma`] is `luma`.
    pub(super) fn transmission(&self, x: f32, y: f32, luma: u8) -> f32 {
        let across = between(self.across(x), self.inside.0);
        let down = between(self.down(y), self.inside.1);
        let pair = bilinear(self.inside.0, across, down, |at| self.pairs[at]);
        Self::through(pair, f32::from(luma))
    }

    /// [`Haze::transmission`] of a run whose lumas are `lumas`.
    pub(super) fn transmission_run(&self, run: &PlaneRun, lumas: &[f32], out: &mut [f32]) {
        let mut pairs = [[0.0; 2]; RUN_PIXELS];
        let (across, down) = (|x: f32| self.across(x), |y: f32| self.down(y));
        bilinear_run(&self.pairs, self.inside, run, across, down, &mut pairs);
        for ((out, &pair), &luma) in out.iter_mut().zip(&pairs).zip(lumas) {
            *out = Self::through(pair, luma);
        }
    }

    /// The position on the part inside the frame of the pixel position `x`, and of `y`.
    #[inline]
    fn across(&self, x: f32) -> f32 {
        plane_position(x, self.plane.0, self.source_width) - self.start.0 as f32
    }

    #[inline]
    fn down(&self, y: f32) -> f32 {
        plane_position(y, self.plane.1, self.source_height) - self.start.1 as f32
    }

    #[inline]
    fn through([a, b]: [f32; 2], luma: f32) -> f32 {
        (a * (luma / 255.0) + b).clamp(0.0, 1.0)
    }
}

/// The two samples around the position `at` of a line of `samples`, moved inside it, and the weight of the second.
fn between(at: f32, samples: usize) -> (usize, usize, f32) {
    let last = samples.saturating_sub(1);
    let at = at.clamp(0.0, last as f32);
    let low = at as usize;
    (low, (low + 1).min(last), at - low as f32)
}

/// The values between four samples of a plane with rows of `width`, `N` values each. The rows first, then down: the other
/// order rounds in another way.
#[inline(always)] // A call for each pixel of a run costs a seventh of the time of haze removal.
fn bilinear<const N: usize>(
    width: usize,
    (left, right, across): (usize, usize, f32),
    (top, bottom, down): (usize, usize, f32),
    sample: impl Fn(usize) -> [f32; N],
) -> [f32; N] {
    let mix = |mut first: [f32; N], second: [f32; N], weight: f32| {
        for (first, second) in first.iter_mut().zip(second) {
            *first += (second - *first) * weight;
        }
        first
    };
    let row = |start: usize| mix(sample(start + left), sample(start + right), across);
    mix(row(top * width), row(bottom * width), down)
}

/// The part of the colour planes inside a black frame: left, top, width and height. A frame is what a letterboxed or
/// pillarboxed thumbnail has: two bars on one axis only, about equally wide and each a third of the side at most. Any
/// other black is part of a dark picture (a night sky, a lamp) and all of it is returned. A sample next to a frame mixes
/// it with the picture, so it is left out too.
fn inside_frame(colours: &[Vec<u8>; 3], width: usize, height: usize) -> (usize, usize, usize, usize) {
    let black = |x: usize, y: usize| colours.iter().all(|plane| plane[y * width + x] <= FRAME_LEVEL);
    let row = |y: usize| (0..width).all(|x| black(x, y));
    let mut top = 0;
    while top < height && row(top) {
        top += 1;
    }
    let mut bottom = height;
    while bottom > top && row(bottom - 1) {
        bottom -= 1;
    }
    let column = |x: usize| (top..bottom).all(|y| black(x, y));
    let mut left = 0;
    while left < width && column(left) {
        left += 1;
    }
    let mut right = width;
    while right > left && column(right - 1) {
        right -= 1;
    }
    let bars = |before: usize, after: usize, side: usize| {
        before > 0 && after > 0 && before.abs_diff(after) <= BAR_SKEW && before.max(after) <= side / 3
    };
    let letterbox = bars(top, height - bottom, height);
    // Bars on both axes surround a subject. A picture that is black all over has none.
    if letterbox == bars(left, width - right, width) {
        return (0, 0, width, height);
    }
    if letterbox {
        (left, right) = (0, width);
    } else {
        (top, bottom) = (0, height);
    }
    if top > 0 && bottom - top > 1 {
        top += 1;
    }
    if bottom < height && bottom - top > 1 {
        bottom -= 1;
    }
    if left > 0 && right - left > 1 {
        left += 1;
    }
    if right < width && right - left > 1 {
        right -= 1;
    }
    (left, top, right - left, bottom - top)
}

/// The least value of the square of `radius` around each sample, cut at the edges.
fn min_filter<T: Copy + Default + PartialOrd>(
    values: &[T],
    width: usize,
    height: usize,
    radius: usize,
) -> Result<Vec<T>, AnalysisError> {
    let smaller = |a: T, b: T| if b < a { b } else { a };
    let mut across = zeroed::<T>(width * height)?;
    for (line, to) in values.chunks_exact(width).zip(across.chunks_exact_mut(width)) {
        for (x, to) in to.iter_mut().enumerate() {
            let window = &line[x.saturating_sub(radius)..(x + radius + 1).min(width)];
            *to = window.iter().copied().fold(line[x], smaller);
        }
    }
    let mut out = zeroed::<T>(width * height)?;
    for (y, to) in out.chunks_exact_mut(width).enumerate() {
        to.copy_from_slice(&across[y * width..][..width]);
        for row in y.saturating_sub(radius)..(y + radius + 1).min(height) {
            for (to, &value) in to.iter_mut().zip(&across[row * width..][..width]) {
                *to = smaller(*to, value);
            }
        }
    }
    Ok(out)
}

/// Per channel the mean colour of the samples with the brightest 0.1 % of the dark channel (all that share the lowest of
/// these levels count), `AIR_FLOOR` at least.
fn air_light(colours: &[Vec<u8>; 3], dark: &[u8]) -> [f32; 3] {
    let mut histogram = [0_usize; 256];
    for &level in dark {
        histogram[usize::from(level)] += 1;
    }
    let wanted = (dark.len() / 1000).max(1);
    let (mut threshold, mut counted) = (u8::MAX, 0);
    loop {
        counted += histogram[usize::from(threshold)];
        if counted >= wanted || threshold == 0 {
            break;
        }
        threshold -= 1;
    }
    let mut sums = [0_u64; 3];
    let mut count = 0_u64;
    for (i, &level) in dark.iter().enumerate() {
        if level >= threshold {
            for (sum, plane) in sums.iter_mut().zip(colours) {
                *sum += u64::from(plane[i]);
            }
            count += 1;
        }
    }
    sums.map(|sum| ((sum as f64 / count.max(1) as f64 / 255.0) as f32).max(AIR_FLOOR))
}

/// The mean over the square of `radius` around each sample, cut at the edges, from a table of running sums.
fn box_mean(values: &[f64], width: usize, height: usize, radius: usize) -> Result<Vec<f64>, AnalysisError> {
    let stride = width + 1;
    let mut table = zeroed::<f64>(stride * (height + 1))?;
    for y in 0..height {
        let mut row = 0.0;
        for x in 0..width {
            row += values[y * width + x];
            table[(y + 1) * stride + x + 1] = table[y * stride + x + 1] + row;
        }
    }
    let mut out = zeroed::<f64>(width * height)?;
    for y in 0..height {
        let (top, bottom) = (y.saturating_sub(radius), (y + radius + 1).min(height));
        for x in 0..width {
            let (left, right) = (x.saturating_sub(radius), (x + radius + 1).min(width));
            let sum = table[bottom * stride + right] - table[top * stride + right] - table[bottom * stride + left]
                + table[top * stride + left];
            out[y * width + x] = sum / ((bottom - top) * (right - left)) as f64;
        }
    }
    Ok(out)
}

/// The guided filter of `input` by `guide`: the mean `a` and `b` of `a * guide + b` around each sample.
fn guided_coefficients(
    guide: &[f64],
    input: &[f64],
    width: usize,
    height: usize,
    radius: usize,
) -> Result<(Vec<f32>, Vec<f32>), AnalysisError> {
    let samples = width * height;
    let mut product = zeroed::<f64>(samples)?;
    let mut square = zeroed::<f64>(samples)?;
    for ((product, &guide), &input) in product.iter_mut().zip(guide).zip(input) {
        *product = guide * input;
    }
    for (square, &guide) in square.iter_mut().zip(guide) {
        *square = guide * guide;
    }
    let mean_guide = box_mean(guide, width, height, radius)?;
    let mean_input = box_mean(input, width, height, radius)?;
    let mean_product = box_mean(&product, width, height, radius)?;
    let mean_square = box_mean(&square, width, height, radius)?;
    let mut a = zeroed::<f64>(samples)?;
    let mut b = zeroed::<f64>(samples)?;
    for i in 0..samples {
        let variance = (mean_square[i] - mean_guide[i] * mean_guide[i]).max(0.0);
        a[i] = (mean_product[i] - mean_guide[i] * mean_input[i]) / (variance + HAZE_EPSILON);
        b[i] = mean_input[i] - a[i] * mean_guide[i];
    }
    let single = |values: Vec<f64>| -> Result<Vec<f32>, AnalysisError> {
        let mut out = zeroed::<f32>(samples)?;
        for (out, value) in out.iter_mut().zip(values) {
            *out = value as f32;
        }
        Ok(out)
    };
    Ok((
        single(box_mean(&a, width, height, radius)?)?,
        single(box_mean(&b, width, height, radius)?)?,
    ))
}

/// One pass of an extended box filter (Gwosdek and others): the `2 * radius + 1` values around a place, and one more at
/// each end with a smaller weight, so that any variance can be had exactly.
#[derive(Debug, Clone, Copy)]
struct Blur {
    radius: usize,
    /// The weight of the two end values, in 1/[`ONE`].
    edge: u64,
}

impl Blur {
    /// Half of a Gaussian of `sigma`: two passes give its variance.
    fn half_of(sigma: f64) -> Self {
        let variance = sigma * sigma / 2.0;
        let radius = (0.5 * (12.0 * variance + 1.0).sqrt() - 0.5).floor().max(0.0);
        let width = 2.0 * radius + 1.0;
        let edge = width * (variance - radius * (radius + 1.0) / 3.0) / (2.0 * ((radius + 1.0).powi(2) - variance));
        Self {
            radius: radius as usize,
            edge: (edge.max(0.0) * ONE as f64).round() as u64,
        }
    }

    /// How far one pass reads to each side.
    fn reach(self) -> usize {
        self.radius + 1
    }

    fn inverse(self) -> f64 {
        1.0 / ((2 * self.radius as u64 + 1) * ONE + 2 * self.edge) as f64
    }

    /// One pass along a line, its end values repeated.
    fn line(self, from: &[u32], to: &mut [u32]) {
        let Some(last) = from.len().checked_sub(1) else {
            return;
        };
        let at = |i: usize| u64::from(from[i.min(last)]);
        let (radius, inverse) = (self.radius, self.inverse());
        let mut sum = radius as u64 * at(0) + (0..=radius).map(at).sum::<u64>();
        for (x, to) in to.iter_mut().enumerate() {
            let before = at(x.saturating_sub(radius + 1));
            let after = at(x + radius + 1);
            *to = ((sum * ONE + self.edge * (before + after)) as f64 * inverse + 0.5) as u32;
            sum = sum + after - at(x.saturating_sub(radius));
        }
    }

    /// One pass down the columns of the rows of `width`, the first and last row repeated. `sums` has `width` entries.
    fn columns(self, from: &[u32], to: &mut [u32], width: usize, sums: &mut [u64]) {
        let Some(last) = (from.len() / width).checked_sub(1) else {
            return;
        };
        let row = |y: usize| &from[y.min(last) * width..][..width];
        let (radius, inverse) = (self.radius, self.inverse());
        for (sum, &value) in sums.iter_mut().zip(row(0)) {
            *sum = radius as u64 * u64::from(value);
        }
        for y in 0..=radius {
            for (sum, &value) in sums.iter_mut().zip(row(y)) {
                *sum += u64::from(value);
            }
        }
        for (y, to) in to.chunks_exact_mut(width).enumerate() {
            let before = row(y.saturating_sub(radius + 1));
            let after = row(y + radius + 1);
            let leaving = row(y.saturating_sub(radius));
            for (x, (to, sum)) in to.iter_mut().zip(sums.iter_mut()).enumerate() {
                let ends = u64::from(before[x]) + u64::from(after[x]);
                *to = ((*sum * ONE + self.edge * ends) as f64 * inverse + 0.5) as u32;
                *sum = *sum + u64::from(after[x]) - u64::from(leaving[x]);
            }
        }
    }

    /// Two passes along each axis over `plane`, rows of `width`, in place; `other` is as long.
    fn gaussian(self, plane: &mut [u32], other: &mut [u32], width: usize, sums: &mut [u64]) {
        for (line, other) in plane.chunks_exact_mut(width).zip(other.chunks_exact_mut(width)) {
            self.line(line, other);
            self.line(other, line);
        }
        self.columns(plane, other, width, sums);
        self.columns(other, plane, width, sums);
    }
}

/// The working memory of one thread: two blurred strips, a spare one and the column sums.
struct Strips {
    fine: Vec<u32>,
    coarse: Vec<u32>,
    spare: Vec<u32>,
    sums: Vec<u64>,
}

/// The fine structure of the luma of one picture, 2 bytes a pixel: a narrow blur less a wide one.
#[derive(Debug, Clone)]
pub struct TextureBand {
    width: usize,
    height: usize,
    /// In 1/64 of a level.
    values: Vec<i16>,
}

impl TextureBand {
    /// The band of `src`, which must be the whole upright picture, its pixels read as [`Analysis::of`] reads them.
    pub fn of(src: &PixelBuffer, cancel: &CancelToken) -> Result<Self, AnalysisError> {
        let source = Source::of(src)?;
        check(cancel)?;
        let pixels = i64::from(src.width()) * i64::from(src.height());
        let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let threads = worker_count(pixels, source.stride, available).min(MAX_BAND_THREADS);
        let values = band_values(&source, BAND_ROWS, threads, cancel)?;
        Ok(Self {
            width: source.width,
            height: source.height,
            values,
        })
    }

    /// Bytes held by the band.
    pub fn byte_size(&self) -> usize {
        self.values.len() * size_of::<i16>()
    }

    /// The band, in 8-bit levels, at pixel `(x, y)` of the analysed picture; a position outside is moved to the edge.
    pub(super) fn level(&self, x: f32, y: f32) -> f32 {
        let across = between(x, self.width);
        let down = between(y, self.height);
        let [level] = bilinear(self.width, across, down, |at| {
            [self.values.get(at).map_or(0.0, |&value| f32::from(value))]
        });
        level / 64.0
    }

    /// [`TextureBand::level`] of a run.
    pub(super) fn level_run(&self, run: &PlaneRun, out: &mut [f32]) {
        let row = run.whole_pixels().and_then(|(x, y)| {
            let row = self.values.get(y.checked_mul(self.width)?..)?.get(..self.width)?;
            row.get(x..x.checked_add(run.count)?)
        });
        if let Some(row) = row {
            // Between whole pixels there is nothing to mix.
            for (out, &value) in out.iter_mut().zip(row) {
                *out = f32::from(value) / 64.0;
            }
            return;
        }
        for ((out, &x), &y) in out.iter_mut().zip(&run.x).zip(&run.y).take(run.count) {
            *out = self.level(x, y);
        }
    }
}

/// The band of every pixel, made in pieces of `band_rows` rows on at most `threads` threads; neither changes a value.
fn band_values(
    source: &Source<'_>,
    band_rows: usize,
    threads: usize,
    cancel: &CancelToken,
) -> Result<Vec<i16>, AnalysisError> {
    let (width, height) = (source.width, source.height);
    let mut values = zeroed::<i16>(width.saturating_mul(height))?;
    if values.is_empty() || band_rows == 0 {
        return Ok(values);
    }
    let long = width.max(height) as f64;
    let fine = Blur::half_of(FINE_SIGMA * long);
    let coarse = Blur::half_of(COARSE_SIGMA * long);
    // Rows beyond a band that its two passes down the columns read.
    let margin = 2 * coarse.reach().max(fine.reach());
    let strip = width.saturating_mul(band_rows.saturating_add(2 * margin).min(height));
    let mut strips = Vec::new();
    for _ in 0..threads.clamp(1, height.div_ceil(band_rows)) {
        strips.push(Strips {
            fine: zeroed(strip)?,
            coarse: zeroed(strip)?,
            spare: zeroed(strip)?,
            sums: zeroed(width)?,
        });
    }
    {
        let bands = Mutex::new(values.chunks_mut(width.saturating_mul(band_rows)).enumerate());
        let take = |strips: &mut Strips| {
            while !cancel.is_canceled() {
                // The lock is held only to take a band.
                let next = bands.lock().unwrap_or_else(PoisonError::into_inner).next();
                let Some((index, band)) = next else {
                    break;
                };
                let first = index * band_rows;
                let top = first.saturating_sub(margin);
                let bottom = (first + band.len() / width + margin).min(height);
                let length = (bottom - top) * width;
                let Strips {
                    fine: narrow,
                    coarse: wide,
                    spare,
                    sums,
                } = strips;
                let (narrow, wide, spare) = (&mut narrow[..length], &mut wide[..length], &mut spare[..length]);
                for (row, to) in narrow.chunks_exact_mut(width).enumerate() {
                    let start = (top + row).saturating_mul(source.stride);
                    let Some(pixels) = source.bytes.get(start..start.saturating_add(width * PIXEL)) else {
                        return;
                    };
                    for (to, pixel) in to.iter_mut().zip(pixels.chunks_exact(PIXEL)) {
                        // 1/64 of a level, and 8 more bits for the blurs to round in.
                        *to = u32::from(pixel_luma(source.layout, pixel)) << 14;
                    }
                }
                wide.copy_from_slice(narrow);
                fine.gaussian(narrow, spare, width, sums);
                coarse.gaussian(wide, spare, width, sums);
                let skip = (first - top) * width;
                for ((value, &near), &far) in band.iter_mut().zip(&narrow[skip..]).zip(&wide[skip..]) {
                    // Both are at most 255 << 14, so the difference fits an `i16` after the shift.
                    *value = ((i64::from(near) - i64::from(far) + 128) >> 8) as i16;
                }
            }
        };
        let take = &take;
        std::thread::scope(|scope| {
            let mut strips = strips.iter_mut();
            // This thread works too.
            let own = strips.next();
            for strips in strips {
                scope.spawn(move || take(strips));
            }
            if let Some(strips) = own {
                take(strips);
            }
        });
    }
    check(cancel)?;
    Ok(values)
}

/// One colour channel of a stored pixel of `layout`, not premultiplied; a fully transparent pixel is black.
fn pixel_channel(layout: PixelLayout, pixel: &[u8], channel: usize) -> u8 {
    match (layout, pixel[3]) {
        (PixelLayout::Bgr32, _) | (PixelLayout::Pbgra32, 255) => pixel[channel],
        (PixelLayout::Pbgra32, 0) => 0,
        (PixelLayout::Pbgra32, alpha) => unpremultiply(pixel[channel], alpha),
    }
}

/// The luma of one stored pixel of `layout`.
pub(super) fn pixel_luma(layout: PixelLayout, pixel: &[u8]) -> u8 {
    let (blue, green, red) = (pixel[0], pixel[1], pixel[2]);
    match (layout, pixel[3]) {
        (PixelLayout::Bgr32, _) | (PixelLayout::Pbgra32, 255) => luma(blue, green, red),
        (PixelLayout::Pbgra32, 0) => 0,
        (PixelLayout::Pbgra32, alpha) => luma(
            unpremultiply(blue, alpha),
            unpremultiply(green, alpha),
            unpremultiply(red, alpha),
        ),
    }
}

fn check(cancel: &CancelToken) -> Result<(), AnalysisError> {
    if cancel.is_canceled() {
        Err(AnalysisError::Canceled)
    } else {
        Ok(())
    }
}

fn zeroed<T: Clone + Default>(length: usize) -> Result<Vec<T>, AnalysisError> {
    let mut plane = Vec::new();
    plane.try_reserve_exact(length).map_err(|_| AnalysisError::Memory)?;
    plane.resize(length, T::default());
    Ok(plane)
}

/// The long side becomes [`PLANE_LONG_SIDE`] at most, the other one keeps the shape (rounded, 1 at least).
fn plane_dimensions(width: usize, height: usize) -> (usize, usize) {
    plane_dimensions_within(width, height, PLANE_LONG_SIDE)
}

/// [`plane_dimensions`] with another longest side.
fn plane_dimensions_within(width: usize, height: usize, limit: usize) -> (usize, usize) {
    let long = width.max(height).max(1) as u64;
    let target = long.min(limit as u64);
    let side = |length: usize| ((length as u64 * target + long / 2) / long).max(1) as usize;
    (side(width), side(height))
}

/// The pixels being analysed.
struct Source<'a> {
    bytes: &'a [u8],
    stride: usize,
    width: usize,
    height: usize,
    layout: PixelLayout,
}

impl<'a> Source<'a> {
    fn of(src: &'a PixelBuffer) -> Result<Self, AnalysisError> {
        Ok(Self {
            bytes: src.bytes().map_err(|_| AnalysisError::Disposed)?,
            stride: usize::try_from(src.stride()).unwrap_or(0),
            width: usize::try_from(src.width()).unwrap_or(0),
            height: usize::try_from(src.height()).unwrap_or(0),
            layout: src.layout(),
        })
    }
}

/// The `width` x `height` area average of the luma of `source`, by several threads for a large picture.
fn luma_plane(
    source: &Source<'_>,
    width: usize,
    height: usize,
    cancel: &CancelToken,
) -> Result<Vec<u8>, AnalysisError> {
    let layout = source.layout;
    value_plane(source, width, height, cancel, |pixel| pixel_luma(layout, pixel))
}

/// [`luma_plane`] of whatever `value` reads from a pixel.
fn value_plane(
    source: &Source<'_>,
    width: usize,
    height: usize,
    cancel: &CancelToken,
    value: impl Fn(&[u8]) -> u8 + Sync,
) -> Result<Vec<u8>, AnalysisError> {
    value_planes(source, width, height, cancel, |pixel| [value(pixel)]).map(Vec::into_flattened)
}

/// [`value_plane`] of `N` values of each pixel at once.
fn value_planes<const N: usize>(
    source: &Source<'_>,
    width: usize,
    height: usize,
    cancel: &CancelToken,
    value: impl Fn(&[u8]) -> [u8; N] + Sync,
) -> Result<Vec<[u8; N]>, AnalysisError> {
    let mut plane = Vec::new();
    plane
        .try_reserve_exact(width * height)
        .map_err(|_| AnalysisError::Memory)?;
    plane.resize(width * height, [0; N]);
    let pixels = i64::try_from(source.width as u64 * source.height as u64).unwrap_or(i64::MAX);
    for_each_band(&mut plane, width, pixels, cancel, |first_row, band| {
        average_rows(source, width, height, first_row, band, &value);
    });
    // Rows may be missing after a cancel.
    check(cancel)?;
    Ok(plane)
}

/// Fills `band`, whole rows of the `width` x `height` plane starting at `first_row`. Every source pixel counts in proportion
/// to the area it shares with a sample, in integers: in units of `1 / width` of a source pixel across, a pixel is `width`
/// long and a sample `source.width`; the same down.
fn average_rows<const N: usize>(
    source: &Source<'_>,
    width: usize,
    height: usize,
    first_row: usize,
    band: &mut [[u8; N]],
    value: &impl Fn(&[u8]) -> [u8; N],
) {
    // `chunks_exact_mut(0)` panics.
    if width == 0 || width > PLANE_LONG_SIDE || height == 0 {
        return;
    }
    let (across, down) = (source.width as u64, source.height as u64);
    let (columns, rows) = (width as u64, height as u64);
    let area = (across * down).max(1);
    let mut all = [[0u64; N]; PLANE_LONG_SIDE];
    let sums = &mut all[..width];
    for (row, line) in band.chunks_exact_mut(width).enumerate() {
        let top = (first_row + row) as u64 * down;
        let bottom = top + down;
        sums.fill([0; N]);
        for y in top / rows..bottom.div_ceil(rows) {
            let weight = ((y + 1) * rows).min(bottom) - (y * rows).max(top);
            let start = (y as usize).saturating_mul(source.stride);
            let Some(pixels) = source.bytes.get(start..start.saturating_add(source.width * PIXEL)) else {
                return;
            };
            // The sample being filled and how much of it is left.
            let (mut sample, mut room) = (0, across);
            for pixel in pixels.chunks_exact(PIXEL) {
                let value = value(pixel).map(|value| u64::from(value) * weight);
                if columns < room {
                    add_share(&mut sums[sample], value, columns);
                    room -= columns;
                } else {
                    add_share(&mut sums[sample], value, room);
                    sample += 1;
                    let rest = columns - room;
                    if rest > 0 {
                        add_share(&mut sums[sample], value, rest);
                    }
                    room = across - rest;
                }
            }
        }
        for (to, sum) in line.iter_mut().zip(sums.iter()) {
            *to = sum.map(|sum| u8::try_from((sum + area / 2) / area).unwrap_or(u8::MAX));
        }
    }
}

/// Adds `share` times each of `values` to `sums`.
#[inline]
fn add_share<const N: usize>(sums: &mut [u64; N], values: [u64; N], share: u64) {
    for (sum, value) in sums.iter_mut().zip(values) {
        *sum += value * share;
    }
}

/// Calls `emit(index, sums, count)` for every sample of a `width` x `height` plane (`width` at most [`PLANE_LONG_SIDE`]),
/// with the sums of `value` over the square of `radius` around it, cut at the edges, and the number of samples in it.
fn for_each_window(
    width: usize,
    height: usize,
    radius: usize,
    value: impl Fn(usize) -> [u64; 2],
    mut emit: impl FnMut(usize, [u64; 2], u64),
) {
    let mut all = [[0u64; 2]; PLANE_LONG_SIDE];
    let columns = &mut all[..width];
    let shift = |columns: &mut [[u64; 2]], y: usize, by: fn(u64, u64) -> u64| {
        for (x, column) in columns.iter_mut().enumerate() {
            let [first, second] = value(y * width + x);
            *column = [by(column[0], first), by(column[1], second)];
        }
    };
    for y in 0..radius.min(height) {
        shift(columns, y, u64::wrapping_add);
    }
    for y in 0..height {
        if y + radius < height {
            shift(columns, y + radius, u64::wrapping_add);
        }
        if y > radius {
            shift(columns, y - radius - 1, u64::wrapping_sub);
        }
        let rows = (y + radius + 1).min(height) - y.saturating_sub(radius);
        let mut sums = [0u64; 2];
        for column in columns.iter().take(radius) {
            sums = [sums[0] + column[0], sums[1] + column[1]];
        }
        for x in 0..width {
            if let Some(column) = columns.get(x + radius) {
                sums = [sums[0] + column[0], sums[1] + column[1]];
            }
            if x > radius {
                let column = columns[x - radius - 1];
                sums = [sums[0] - column[0], sums[1] - column[1]];
            }
            let across = (x + radius + 1).min(width) - x.saturating_sub(radius);
            emit(y * width + x, sums, (rows * across) as u64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grey(values: &[u8]) -> Vec<u8> {
        values.iter().flat_map(|&v| [v, v, v, 255]).collect()
    }

    #[test]
    fn three_channels_averaged_at_once_are_those_averaged_one_by_one() {
        for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
            // Over the size at which the plane is made by several threads.
            let (across, down) = (1283, 911);
            let bytes: Vec<u8> = (0..across * down * 4_usize)
                .map(|index| (index.wrapping_mul(2_654_435_761) >> 11) as u8)
                .collect();
            let source = Source {
                bytes: &bytes,
                stride: across * 4,
                width: across,
                height: down,
                layout,
            };
            let cancel = CancelToken::none();
            let (width, height) = (512, 363);
            let together = value_planes(&source, width, height, &cancel, |pixel| {
                std::array::from_fn::<u8, 3, _>(|channel| pixel_channel(layout, pixel, channel))
            })
            .unwrap();
            for channel in 0..3 {
                let alone = value_plane(&source, width, height, &cancel, |pixel| {
                    pixel_channel(layout, pixel, channel)
                })
                .unwrap();
                assert!(alone == together.iter().map(|sample| sample[channel]).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn a_sample_takes_each_pixel_by_the_area_they_share() {
        let bytes = grey(&[0, 90, 255]);
        let source = Source {
            bytes: &bytes,
            stride: 12,
            width: 3,
            height: 1,
            layout: PixelLayout::Bgr32,
        };
        let mut across = [[0u8]; 2];
        let grey_level = |pixel: &[u8]| [pixel_luma(PixelLayout::Bgr32, pixel)];
        average_rows(&source, 2, 1, 0, &mut across, &grey_level);
        assert_eq!(across, [[30], [200]]);

        let source = Source {
            bytes: &bytes,
            stride: 4,
            width: 1,
            height: 3,
            layout: PixelLayout::Bgr32,
        };
        let mut down = [[0u8]; 2];
        average_rows(&source, 1, 2, 0, &mut down, &grey_level);
        assert_eq!(down, [[30], [200]]);
    }

    #[test]
    fn the_plane_does_not_depend_on_how_its_rows_are_shared_out() {
        let (width, height) = (1500, 1000);
        let values: Vec<u8> = (0..width * height).map(|i| (i * 7919 % 251) as u8).collect();
        let bytes = grey(&values);
        let source = Source {
            bytes: &bytes,
            stride: width * PIXEL,
            width,
            height,
            layout: PixelLayout::Bgr32,
        };
        let (across, down) = plane_dimensions(width, height);
        assert_eq!((across, down), (1024, 683));

        let shared = luma_plane(&source, across, down, &CancelToken::none()).expect("plane");
        let mut alone = vec![[0u8]; across * down];
        average_rows(&source, across, down, 0, &mut alone, &|pixel: &[u8]| {
            [pixel_luma(PixelLayout::Bgr32, pixel)]
        });

        assert_eq!(shared, alone.into_flattened());
    }

    #[test]
    fn the_window_sums_are_those_of_the_cut_square() {
        for (width, height, radius) in [(1, 1, 1), (1, 7, 2), (7, 1, 2), (9, 6, 2), (4, 3, 8)] {
            let value = |i: usize| [i as u64 + 1, (i as u64 + 1) * 3];
            let mut seen = 0;
            for_each_window(width, height, radius, value, |i, sums, count| {
                let (x, y) = (i % width, i / width);
                let mut expected = ([0u64; 2], 0);
                for row in y.saturating_sub(radius)..(y + radius + 1).min(height) {
                    for column in x.saturating_sub(radius)..(x + radius + 1).min(width) {
                        let [first, second] = value(row * width + column);
                        expected.0 = [expected.0[0] + first, expected.0[1] + second];
                        expected.1 += 1;
                    }
                }
                assert_eq!((sums, count), expected, "{width}x{height} r{radius} at {x},{y}");
                seen += 1;
            });
            assert_eq!(seen, width * height);
        }
    }

    /// The variance of an impulse after the two passes of `blur` along a line.
    fn impulse_variance(blur: Blur) -> f64 {
        let mut line = vec![0_u32; 401];
        line[200] = 255 << 14;
        let mut other = vec![0_u32; 401];
        blur.line(&line, &mut other);
        blur.line(&other, &mut line);
        let weight: f64 = line.iter().map(|&v| f64::from(v)).sum();
        let spread: f64 = line
            .iter()
            .enumerate()
            .map(|(x, &v)| (x as f64 - 200.0).powi(2) * f64::from(v))
            .sum();
        spread / weight
    }

    #[test]
    fn two_box_passes_have_the_variance_of_the_gaussian() {
        // A variance of 1 per pass: radius 1 and end weights of a sixth.
        let one = Blur::half_of(2.0_f64.sqrt());
        assert_eq!((one.radius, one.edge), (1, 10_923));
        // The two blurs of a picture 2048 and 8256 pixels long.
        for sigma in [0.512, 3.2768, 2.064, 13.2096] {
            let variance = impulse_variance(Blur::half_of(sigma));
            let expected = sigma * sigma;
            assert!((variance - expected).abs() <= expected * 0.02, "{sigma}: {variance}");
        }
        assert_eq!(2 * Blur::half_of(COARSE_SIGMA * 8256.0).reach(), 32);
    }

    #[test]
    fn the_band_made_in_pieces_is_the_band_of_the_whole_picture() {
        let (width, height) = (2000, 90);
        let values: Vec<u8> = (0..width * height).map(|i| (i * 7919 % 251) as u8).collect();
        let bytes = grey(&values);
        let source = Source {
            bytes: &bytes,
            stride: width * PIXEL,
            width,
            height,
            layout: PixelLayout::Bgr32,
        };
        let cancel = CancelToken::none();
        let whole = band_values(&source, height, 1, &cancel).expect("band");

        assert!(whole.iter().any(|&value| value != 0));
        for (band_rows, threads) in [(7, 3), (32, 2), (1, 6)] {
            let pieces = band_values(&source, band_rows, threads, &cancel).expect("band");
            assert!(pieces == whole, "{band_rows} rows, {threads} threads");
        }
    }

    #[test]
    fn the_box_mean_is_that_of_the_cut_square() {
        let (width, height, radius) = (7, 5, 2);
        let values: Vec<f64> = (0..width * height).map(|i| (i * i % 23) as f64).collect();

        let means = box_mean(&values, width, height, radius).expect("means");

        for (i, &mean) in means.iter().enumerate() {
            let (x, y) = (i % width, i / width);
            let mut window = Vec::new();
            for row in y.saturating_sub(radius)..(y + radius + 1).min(height) {
                for column in x.saturating_sub(radius)..(x + radius + 1).min(width) {
                    window.push(values[row * width + column]);
                }
            }
            let expected = window.iter().sum::<f64>() / window.len() as f64;
            assert!((mean - expected).abs() < 1e-9, "{x},{y}: {mean}, not {expected}");
        }
    }

    #[test]
    fn the_guided_filter_keeps_the_edge_of_the_guide_and_drops_the_grain() {
        let (width, height) = (8, 4);
        // A step in both, and a checkerboard of 0.05 in the input only. A plain mean would give 0.66 and 0.54 at
        // the step, the input itself 0.85 or 0.95 and 0.25 or 0.35.
        let guide: Vec<f64> = (0..width * height)
            .map(|i| if i % width < 4 { 0.2 } else { 0.8 })
            .collect();
        let input: Vec<f64> = (0..width * height)
            .map(|i| {
                let step = if i % width < 4 { 0.9 } else { 0.3 };
                let grain = if (i % width + i / width) % 2 == 0 { 0.05 } else { -0.05 };
                step + grain
            })
            .collect();

        let (a, b) = guided_coefficients(&guide, &input, width, height, 2).expect("filter");

        let expected = [
            (0, [0.8999, 0.8988, 0.8982, 0.8951, 0.3049, 0.3018, 0.3012, 0.3001]),
            (3, [0.8987, 0.8988, 0.8982, 0.8980, 0.3020, 0.3018, 0.3012, 0.3013]),
        ];
        for (y, row) in expected {
            for (x, expected) in row.into_iter().enumerate() {
                let i = y * width + x;
                let out = f64::from(a[i]) * guide[i] + f64::from(b[i]);
                assert!((out - expected).abs() < 2e-4, "{x},{y}: {out}, not {expected}");
            }
        }
        assert!((a[3] + 0.783_736).abs() < 1e-4, "{}", a[3]);
        assert!((b[3] - 1.051_868).abs() < 1e-4, "{}", b[3]);
    }

    #[test]
    fn a_uniform_picture_has_no_band() {
        let bytes = grey(&[137; 700 * 40]);
        let source = Source {
            bytes: &bytes,
            stride: 700 * PIXEL,
            width: 700,
            height: 40,
            layout: PixelLayout::Bgr32,
        };

        let band = band_values(&source, 16, 2, &CancelToken::none()).expect("band");

        assert!(band.iter().all(|&value| value == 0));
    }
}
