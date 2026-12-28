//! Rust-only (no C# counterpart): merges the linear RAW frames of a bracket into one picture with more range.
//!
//! The frames are added one at a time, the reference frame first, so only one decoded frame has to be in memory. Every
//! sample is carried to the exposure of the reference (`value / light * reference light`) and weighted by how far it is
//! from black and from white, channel by channel. A pixel with one clipped channel counts as clipped in all three: the
//! sensor is cut before the colour matrix, so its other channels are wrong too. A channel that no frame measured takes
//! the value of the brightest frame where it is black, or else of the darkest one where it is clipped. The same frames
//! give the same bytes, with any number of threads.

use std::fmt;

use pr_core::sync::CancelToken;

use super::align::Homography;
use super::pyramid::Workers;
use super::warp::CoveredArea;
use crate::raw_linear::LinearImage;

/// Fewest frames of a merge.
pub const MIN_FRAMES: usize = 2;
/// Most frames of a merge.
pub const MAX_FRAMES: usize = 7;

/// A sample from this part of white on says nothing.
const CLIPPED: f32 = 0.98;
/// A sample up to this part of white says nothing.
const BLACK: f32 = 1.0 / 256.0;
/// The largest difference in luma from the reference that is not movement.
const MOVING: f32 = 0.3;
/// The least luma, as a part of white, of a reference pixel that movement is judged against.
const WELL_EXPOSED: f32 = 0.02;
/// Slack of the frame edges, in pixels: rounding must not cut off the edge of an exact alignment.
const EPSILON: f64 = 1e-6;
/// Largest brightness factor of a frame, either way: the sums stay finite.
const GAIN_LIMIT: f64 = 1e30;
/// Added to the code of a black stand-in, so that it differs from a clipped one.
const BLACK_CODE: usize = 8;

/// How a merge is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RadianceOptions {
    /// Leave out what differs from the reference by more than 30 % in luma, where the reference is well exposed.
    pub reduce_moving: bool,
    /// Threads; 0 for one per core.
    pub threads: usize,
}

/// Why no merged picture was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadianceError {
    /// An empty area, a damaged frame, or an exposure that is not a positive number.
    InvalidInput,
    /// Fewer than [`MIN_FRAMES`] or more than [`MAX_FRAMES`].
    FrameCount,
    OutOfMemory,
    Canceled,
}

impl fmt::Display for RadianceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInput => "A photo or its exposure cannot be used for the merge.",
            Self::FrameCount => "A merge needs 2 to 7 photos.",
            Self::OutOfMemory => "There is not enough memory to merge the photos.",
            Self::Canceled => "Merging was canceled.",
        })
    }
}

impl std::error::Error for RadianceError {}

/// The merged picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub width: usize,
    pub height: usize,
    /// `width x height x 3` samples in R, G, B order; the largest is 65535 unless the picture is all zero.
    pub rgb: Vec<u16>,
    /// `log2` of the linear value of 65535, `1.0` being display white (the sensor white of a reference decoded with
    /// scale 1). This is the `BaselineExposure` of a DNG that holds [`Self::rgb`].
    pub max_log2: f32,
}

/// The weighted sums of one pixel. Per channel a positive weight counts measured samples; a negative one is the code of
/// the frame whose unweighted value `sum` holds meanwhile.
#[derive(Debug, Clone, Copy, Default)]
struct Cell {
    sum: [f32; 3],
    weight: [f32; 3],
}

/// The most memory a merge over `area` holds at once, the result included, without the decoded frames.
pub fn estimate_bytes(area: CoveredArea) -> u64 {
    let pixel = (size_of::<Cell>() + 3 * size_of::<u16>()) as u64;
    (area.width as u64)
        .saturating_mul(area.height as u64)
        .saturating_mul(pixel)
}

/// A merge in the making.
#[derive(Debug)]
pub struct Radiance {
    area: CoveredArea,
    reference_light: f64,
    reduce_moving: bool,
    cells: Vec<Cell>,
    /// Luma of the reference per pixel, negative where it is not well exposed; empty without `reduce_moving`.
    reference_luma: Vec<f32>,
    /// Exposure of every added frame over that of the reference.
    ratios: [f64; MAX_FRAMES],
    frames: usize,
    /// A canceled [`Self::add`] left the sums half made.
    canceled: bool,
    workers: Workers,
}

impl Radiance {
    /// An empty merge over `area` of the (turned) reference frame, whose exposure is `reference_light`.
    ///
    /// # Errors
    /// [`RadianceError::InvalidInput`], [`RadianceError::OutOfMemory`].
    pub fn new(area: CoveredArea, reference_light: f64, options: RadianceOptions) -> Result<Self, RadianceError> {
        if area.width == 0 || area.height == 0 || !(reference_light.is_finite() && reference_light > 0.0) {
            return Err(RadianceError::InvalidInput);
        }
        let pixels = area.width.checked_mul(area.height).ok_or(RadianceError::OutOfMemory)?;
        let cells = filled(pixels, Cell::default())?;
        let reference_luma = if options.reduce_moving {
            filled(pixels, -1.0_f32)?
        } else {
            Vec::new()
        };
        let threads = match options.threads {
            0 => std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            threads => threads,
        };
        Ok(Self {
            area,
            reference_light,
            reduce_moving: options.reduce_moving,
            cells,
            reference_luma,
            ratios: [0.0; MAX_FRAMES],
            frames: 0,
            canceled: false,
            workers: Workers::new(threads, 1).ok_or(RadianceError::OutOfMemory)?,
        })
    }

    /// Bytes of the working buffers held now.
    pub fn held_bytes(&self) -> u64 {
        (self.cells.capacity() as u64 * size_of::<Cell>() as u64)
            .saturating_add(self.reference_luma.capacity() as u64 * size_of::<f32>() as u64)
    }

    /// Adds one frame; the reference frame must be the first. `quarter_turn` clockwise quarters turn `frame` the way it
    /// is shown, `homography` carries a pixel of the turned reference to the turned frame (`None`: the same pixel), and
    /// `light` is the exposure of the frame in the unit of the reference light. Where the frame does not reach, it adds
    /// nothing.
    ///
    /// Every frame must be decoded with [`HighlightMode::Clip`](crate::raw_linear::HighlightMode::Clip) and
    /// [`fixed_white`](crate::raw_linear::LinearOptions::fixed_white): otherwise a clipped sample can lie below white
    /// and is taken as measured, and the frames do not share one scale. This is not checked.
    ///
    /// # Errors
    /// [`RadianceError`]; after [`RadianceError::Canceled`] the merge cannot go on.
    pub fn add(
        &mut self,
        frame: &LinearImage,
        quarter_turn: u8,
        homography: Option<Homography>,
        light: f64,
        cancel: &CancelToken,
    ) -> Result<(), RadianceError> {
        self.canceled |= cancel.is_canceled();
        if self.canceled {
            return Err(RadianceError::Canceled);
        }
        if self.frames >= MAX_FRAMES {
            return Err(RadianceError::FrameCount);
        }
        let source = Source::new(frame, quarter_turn)?;
        let ratio = light / self.reference_light;
        let gain = f64::from(frame.scale) / ratio;
        if !(ratio > 0.0 && (GAIN_LIMIT.recip()..=GAIN_LIMIT).contains(&gain)) {
            return Err(RadianceError::InvalidInput);
        }
        let gain = gain as f32;
        let index = self.frames;
        self.ratios[index] = ratio;
        let ratios = self.ratios;
        let area = self.area;
        let homography = homography.unwrap_or(Homography::IDENTITY);
        let at = move |column: usize, row: usize| -> Option<Sample> {
            let (u, v) = homography.map((area.x + column) as f64, (area.y + row) as f64)?;
            source.sample(u, v)
        };
        // Empty while the reference itself is added.
        let reference: &[f32] = if index == 0 { &[] } else { &self.reference_luma };
        self.workers.rows(&mut self.cells, area.width, |row, cells, _| {
            if cancel.is_canceled() {
                return;
            }
            for (column, cell) in cells.iter_mut().enumerate() {
                let Some(sample) = at(column, row) else {
                    continue;
                };
                let expected = reference.get(row * area.width + column);
                if expected.is_some_and(|&expected| moved(expected, &sample, gain)) {
                    continue;
                }
                gather(cell, &sample, gain, index, &ratios);
            }
        });
        if index == 0 && self.reduce_moving {
            self.workers
                .rows(&mut self.reference_luma, area.width, |row, lumas, _| {
                    if cancel.is_canceled() {
                        return;
                    }
                    for (column, value) in lumas.iter_mut().enumerate() {
                        *value = at(column, row)
                            .filter(|sample| !sample.clipped && luma(sample.raw) >= WELL_EXPOSED)
                            .map_or(-1.0, |sample| luma(sample.raw) * gain);
                    }
                });
        }
        // Cancelling is one-way, so a row that was skipped is seen here.
        if cancel.is_canceled() {
            self.canceled = true;
            return Err(RadianceError::Canceled);
        }
        self.frames += 1;
        Ok(())
    }

    /// The merged picture, normalised so that nothing is cut.
    ///
    /// # Errors
    /// [`RadianceError::FrameCount`], [`RadianceError::OutOfMemory`], [`RadianceError::Canceled`] after a canceled add.
    pub fn finish(mut self) -> Result<Merged, RadianceError> {
        if self.canceled {
            return Err(RadianceError::Canceled);
        }
        if self.frames < MIN_FRAMES {
            return Err(RadianceError::FrameCount);
        }
        self.reference_luma = Vec::new();
        let mut max = 0.0_f32;
        for cell in &mut self.cells {
            for (sum, &weight) in cell.sum.iter_mut().zip(&cell.weight) {
                if weight > 0.0 {
                    *sum /= weight;
                }
                max = max.max(*sum);
            }
        }
        let length = self.cells.len().checked_mul(3).ok_or(RadianceError::OutOfMemory)?;
        let mut rgb: Vec<u16> = Vec::new();
        rgb.try_reserve_exact(length).map_err(|_| RadianceError::OutOfMemory)?;
        let scale = if max > 0.0 { 65535.0 / max } else { 0.0 };
        // The cast saturates, and no value is above `max`.
        rgb.extend(
            self.cells
                .iter()
                .flat_map(|cell| cell.sum.map(|value| (value * scale + 0.5) as u16)),
        );
        Ok(Merged {
            width: self.area.width,
            height: self.area.height,
            rgb,
            max_log2: if max > 0.0 { max.log2() } else { 0.0 },
        })
    }
}

/// `len` copies of `value`; an allocation failure is an error, not an abort.
fn filled<T: Clone>(len: usize, value: T) -> Result<Vec<T>, RadianceError> {
    super::filled(len, value).map_err(|_| RadianceError::OutOfMemory)
}

/// What one frame shows at one place, as parts of its white.
#[derive(Debug, Clone, Copy)]
struct Sample {
    raw: [f32; 3],
    /// A pixel the values were made from is clipped in some channel.
    clipped: bool,
}

/// The pixels of one frame, read the way it is shown.
#[derive(Debug, Clone, Copy)]
struct Source<'a> {
    rgb: &'a [u16],
    width: usize,
    height: usize,
    turn: u8,
}

impl<'a> Source<'a> {
    fn new(frame: &'a LinearImage, quarter_turn: u8) -> Result<Self, RadianceError> {
        let width = usize::try_from(frame.width).unwrap_or(0);
        let height = usize::try_from(frame.height).unwrap_or(0);
        let samples = width.checked_mul(height).and_then(|pixels| pixels.checked_mul(3));
        let scale_is_valid = frame.scale.is_finite() && frame.scale > 0.0;
        if width == 0 || height == 0 || samples != Some(frame.rgb.len()) || !scale_is_valid {
            return Err(RadianceError::InvalidInput);
        }
        Ok(Self {
            rgb: &frame.rgb,
            width,
            height,
            turn: quarter_turn % 4,
        })
    }

    /// The bilinear value at `(u, v)` of the turned frame; `None` outside it.
    fn sample(&self, u: f64, v: f64) -> Option<Sample> {
        let (right, bottom) = ((self.width - 1) as f64, (self.height - 1) as f64);
        let (across, down) = if self.turn % 2 == 0 {
            (right, bottom)
        } else {
            (bottom, right)
        };
        let inside = |at: f64, last: f64| (-EPSILON..=last + EPSILON).contains(&at);
        if !(inside(u, across) && inside(v, down)) {
            return None;
        }
        let (u, v) = (u.clamp(0.0, across), v.clamp(0.0, down));
        // The stored position of the turned one.
        let (x, y) = match self.turn {
            0 => (u, v),
            1 => (v, bottom - u),
            2 => (right - u, bottom - v),
            _ => (right - v, u),
        };
        let (left, above) = (x.floor(), y.floor());
        let (fx, fy) = ((x - left) as f32, (y - above) as f32);
        // Both are within the frame.
        let (x0, y0) = (left as usize, above as usize);
        // A neighbour without a share is not read: a clipped one must not spoil an exact position.
        let x1 = if fx > 0.0 { (x0 + 1).min(self.width - 1) } else { x0 };
        let y1 = if fy > 0.0 { (y0 + 1).min(self.height - 1) } else { y0 };
        let tap = |x: usize, y: usize, channel: usize| f32::from(self.rgb[(y * self.width + x) * 3 + channel]);
        let mut sample = Sample {
            raw: [0.0; 3],
            clipped: false,
        };
        for (channel, raw) in sample.raw.iter_mut().enumerate() {
            let taps = [
                tap(x0, y0, channel),
                tap(x1, y0, channel),
                tap(x0, y1, channel),
                tap(x1, y1, channel),
            ];
            let top = taps[0] + (taps[1] - taps[0]) * fx;
            let low = taps[2] + (taps[3] - taps[2]) * fx;
            *raw = (top + (low - top) * fy) / 65535.0;
            sample.clipped |= taps.iter().any(|&value| value / 65535.0 >= CLIPPED);
        }
        Some(sample)
    }
}

/// Linear luma of sRGB primaries.
fn luma([red, green, blue]: [f32; 3]) -> f32 {
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

/// Whether `sample` shows something else than the reference, whose luma is `expected` (negative: not judged).
fn moved(expected: f32, sample: &Sample, gain: f32) -> bool {
    if expected < 0.0 {
        return false;
    }
    let found = luma(sample.raw) * gain;
    // With a clipped channel the luma is only a lower bound.
    found > expected * (1.0 + MOVING) || (!sample.clipped && found < expected * (1.0 - MOVING))
}

/// How much a measured sample counts: a hat between black and white.
fn hat(raw: f32) -> f32 {
    (raw - BLACK).min(CLIPPED - raw).max(0.0)
}

/// Adds the sample of frame `index` to `cell`.
fn gather(cell: &mut Cell, sample: &Sample, gain: f32, index: usize, ratios: &[f64; MAX_FRAMES]) {
    for (channel, &raw) in sample.raw.iter().enumerate() {
        let value = raw * gain;
        let weight = if sample.clipped { 0.0 } else { hat(raw) };
        let held = cell.weight[channel];
        if weight > 0.0 {
            if held > 0.0 {
                cell.sum[channel] += value * weight;
                cell.weight[channel] += weight;
            } else {
                cell.sum[channel] = value * weight;
                cell.weight[channel] = weight;
            }
        } else if held <= 0.0 {
            // A stand-in. A black one is a measurement, a clipped one only a lower bound, so black goes first.
            let black = !sample.clipped;
            let better = if held == 0.0 {
                true
            } else {
                // A code is a small whole number, exact in `f32`.
                let code = (-held) as usize;
                let held_black = code > BLACK_CODE;
                let held_ratio = ratios[(code - 1) % BLACK_CODE];
                match (black, held_black) {
                    (true, true) => ratios[index] > held_ratio,
                    (false, false) => ratios[index] < held_ratio,
                    (found, _) => found,
                }
            };
            if better {
                let code = index + 1 + if black { BLACK_CODE } else { 0 };
                cell.sum[channel] = value;
                cell.weight[channel] = -(code as f32);
            }
        }
    }
}
