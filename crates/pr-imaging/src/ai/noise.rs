//! Noise reduction of sensor data in tiles. Each tile goes to linear Rec.2020, through the model and back; tiles are
//! joined by a weighted overlap, and a row is handed on as soon as no later tile reaches it, so no picture of floats is
//! ever held whole.

use std::time::{Duration, Instant};

use pr_ai::tiles::{Tile, Tiling};
use pr_core::sync::{CancelToken, Canceled};

use super::StepError;
use crate::raw_linear::LinearImage;

/// Side of the square the model reads.
pub const TILE: u32 = 512;
/// How far neighbouring tiles overlap.
pub const OVERLAP: u32 = 64;

const SIDE: usize = TILE as usize;
const PLANE: usize = SIDE * SIDE;
/// The stored samples reach this far above the input's: the gain of the whole picture is known only at its end.
const HEADROOM: f64 = 1.25;

/// Linear sRGB to linear Rec.2020 (ITU-R BT.2087), and back.
const TO_REC2020: [[f32; 3]; 3] = [
    [0.627_404, 0.329_283, 0.043_313],
    [0.069_097, 0.919_540, 0.011_362],
    [0.016_391, 0.088_013, 0.895_595],
];
const TO_SRGB: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641, -0.072_850],
    [-0.124_550, 1.132_9, -0.008_349],
    [-0.018_151, -0.100_579, 1.118_73],
];

/// Why [`denoise`] gave nothing: its own reason, or one of the model or of the taker of the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenoiseError<E> {
    Step(StepError),
    Outside(E),
}

impl<E> From<StepError> for DenoiseError<E> {
    fn from(error: StepError) -> Self {
        Self::Step(error)
    }
}

impl<E> From<Canceled> for DenoiseError<E> {
    fn from(_: Canceled) -> Self {
        Self::Step(StepError::Canceled)
    }
}

/// Where the time of a [`denoise_timed`] went outside the model.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenoiseTimes {
    /// Choosing the brightest tile and making the planes of the tiles.
    pub prepare: Duration,
    /// Joining the answers and bringing them back to samples.
    pub join: Duration,
    /// Inside the taker of the rows.
    pub rows: Duration,
}

/// What [`denoise`] holds of a `width` x `height` picture besides the picture and one tile.
#[must_use]
pub fn working_bytes(width: u32, height: u32) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height.min(TILE)))
        .saturating_mul(3 * 4)
}

/// How many tiles [`denoise`] gives the model for a `width` x `height` picture.
#[must_use]
pub fn tile_count(width: u32, height: u32) -> usize {
    Tiling::new(width, height, TILE, OVERLAP).map_or(0, |tiling| tiling.tiles().len())
}

fn apply(matrix: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    matrix.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

struct Source<'a> {
    rgb: &'a [u16],
    width: usize,
    height: usize,
    /// The linear value of one step of a sample.
    unit: f32,
}

impl Source<'_> {
    fn rec2020(&self, x: usize, y: usize) -> [f32; 3] {
        let at = (y * self.width + x) * 3;
        let linear = [0, 1, 2].map(|c| f32::from(self.rgb[at + c]) * self.unit);
        apply(&TO_REC2020, linear)
    }

    /// The planes the model reads; a picture smaller than the tile repeats its last column and row.
    fn tile(&self, tile: &Tile) -> Vec<f32> {
        let (left, top) = (tile.x as usize, tile.y as usize);
        let mut data = vec![0.0f32; 3 * PLANE];
        for dy in 0..SIDE {
            let y = (top + dy).min(self.height - 1);
            for dx in 0..SIDE {
                let value = self.rec2020((left + dx).min(self.width - 1), y);
                for (c, v) in value.into_iter().enumerate() {
                    data[c * PLANE + dy * SIDE + dx] = v;
                }
            }
        }
        data
    }

    fn brightness(&self, tile: &Tile) -> u64 {
        let (left, length) = (tile.x as usize, tile.width as usize * 3);
        (tile.y..tile.y + tile.height)
            .map(|y| {
                let start = (y as usize * self.width + left) * 3;
                self.rgb[start..start + length]
                    .iter()
                    .map(|&v| u64::from(v))
                    .sum::<u64>()
            })
            .sum()
    }
}

fn sum(values: &[f32]) -> f64 {
    values.iter().map(|&v| f64::from(v)).sum()
}

fn answer_of<E>(
    model: &mut dyn FnMut(Vec<f32>, usize) -> Result<Vec<f32>, E>,
    data: Vec<f32>,
    total: usize,
) -> Result<Vec<f32>, DenoiseError<E>> {
    let answer = model(data, total).map_err(DenoiseError::Outside)?;
    if answer.len() != 3 * PLANE {
        return Err(StepError::Shape.into());
    }
    if answer.iter().any(|v| !v.is_finite()) {
        return Err(StepError::NotFinite.into());
    }
    Ok(answer)
}

/// Denoises `image` and hands `rows` whole rows of red, green, blue samples, top to bottom. Returns the scale of those
/// samples, as [`LinearImage::scale`] is read.
///
/// `model` gets a tile as planes of [`TILE`] x [`TILE`] linear Rec.2020 values, with the number of tiles; it is asked
/// once for each. Its answer is on a scale of its own, which one gain for the whole picture brings back, never one per
/// tile: the samples are first written with the gain of the brightest tile, and the returned scale corrects it.
pub fn denoise<E>(
    image: &LinearImage,
    cancel: &CancelToken,
    model: &mut dyn FnMut(Vec<f32>, usize) -> Result<Vec<f32>, E>,
    rows: &mut dyn FnMut(&[u16]) -> Result<(), E>,
) -> Result<f32, DenoiseError<E>> {
    denoise_timed(image, cancel, model, rows, &mut DenoiseTimes::default())
}

/// [`denoise`], which also says in `times` where the time went; `times` is filled only on success.
pub fn denoise_timed<E>(
    image: &LinearImage,
    cancel: &CancelToken,
    model: &mut dyn FnMut(Vec<f32>, usize) -> Result<Vec<f32>, E>,
    rows: &mut dyn FnMut(&[u16]) -> Result<(), E>,
    times: &mut DenoiseTimes,
) -> Result<f32, DenoiseError<E>> {
    let width = u32::try_from(image.width).map_err(|_| StepError::Shape)?;
    let height = u32::try_from(image.height).map_err(|_| StepError::Shape)?;
    let tiling = Tiling::new(width, height, TILE, OVERLAP).ok_or(StepError::Shape)?;
    let source = Source {
        rgb: &image.rgb,
        width: width as usize,
        height: height as usize,
        unit: image.scale / 65_535.0,
    };
    let length = source.width.checked_mul(source.height).and_then(|n| n.checked_mul(3));
    if length != Some(image.rgb.len()) || !(image.scale.is_finite() && image.scale > 0.0) {
        return Err(StepError::Shape.into());
    }
    let tiles = tiling.tiles();
    let total = tiles.len();

    let started = Instant::now();
    let (mut probe, mut most) = (0, 0);
    for (at, tile) in tiles.iter().enumerate() {
        let brightness = source.brightness(tile);
        if brightness > most {
            (probe, most) = (at, brightness);
        }
    }
    cancel.check()?;
    let data = source.tile(&tiles[probe]);
    let mut prepare = started.elapsed();
    let asked = sum(&data);
    let answer = answer_of(model, data, total)?;
    let ratio = asked / sum(&answer);
    let provisional = if ratio.is_finite() && ratio > 0.0 { ratio } else { 1.0 };
    let mut probed = Some(answer);

    let limit = f64::from(image.scale) * HEADROOM;
    let to_sample = (65_535.0 / limit) as f32;
    let gain = provisional as f32;
    // The rows that the current row of tiles reaches.
    let band_rows = tiles[0].height as usize;
    let row = source.width * 3;
    let mut band = vec![0.0f32; band_rows * row];
    let mut out = Vec::new();
    let (mut given, mut answered) = (0.0f64, 0.0f64);
    let (mut flushed, mut blended, mut taken) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    // Hands on the first `count` rows of the band, which start at row `first` of the picture.
    let mut flush = |band: &mut [f32], first: usize, count: usize| -> Result<(), DenoiseError<E>> {
        cancel.check()?;
        let started = Instant::now();
        let done = count * row;
        out.clear();
        out.reserve(done);
        for pixel in band[..done].chunks_exact(3) {
            answered += sum(pixel);
            let value = apply(&TO_SRGB, [pixel[0] * gain, pixel[1] * gain, pixel[2] * gain]);
            out.extend(value.map(|v| (v * to_sample).round().clamp(0.0, 65_535.0) as u16));
        }
        for y in first..first + count {
            for x in 0..source.width {
                given += sum(&source.rec2020(x, y));
            }
        }
        flushed += started.elapsed();
        let started = Instant::now();
        rows(&out).map_err(DenoiseError::Outside)?;
        taken += started.elapsed();
        band.copy_within(done.., 0);
        let kept = band.len() - done;
        band[kept..].fill(0.0);
        Ok(())
    };

    let mut first = 0;
    for (at, tile) in tiles.iter().enumerate() {
        cancel.check()?;
        let (left, top) = (tile.x as usize, tile.y as usize);
        if top > first {
            flush(&mut band, first, top - first)?;
            first = top;
        }
        let kept = if at == probe { probed.take() } else { None };
        let answer = match kept {
            Some(answer) => answer,
            None => {
                let started = Instant::now();
                let data = source.tile(tile);
                prepare += started.elapsed();
                answer_of(model, data, total)?
            }
        };
        let started = Instant::now();
        for (dy, y) in (0..tile.height as usize).zip(tile.y..) {
            for (dx, x) in (0..tile.width as usize).zip(tile.x..) {
                let weight = tiling.weight(tile, x, y);
                let into = (top - first + dy) * row + (left + dx) * 3;
                for c in 0..3 {
                    band[into + c] += weight * answer[c * PLANE + dy * SIDE + dx];
                }
            }
        }
        blended += started.elapsed();
    }
    flush(&mut band, first, source.height - first)?;

    let ratio = given / answered;
    let correction = if ratio.is_finite() && ratio > 0.0 {
        ratio / provisional
    } else {
        1.0
    };
    let scale = (limit * correction) as f32;
    if !(scale.is_finite() && scale > 0.0) {
        return Err(StepError::NotFinite.into());
    }
    *times = DenoiseTimes {
        prepare,
        join: flushed + blended,
        rows: taken,
    };
    Ok(scale)
}
