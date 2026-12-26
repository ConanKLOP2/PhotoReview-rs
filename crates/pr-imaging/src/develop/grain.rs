//! Film grain (Rust-only): a value noise laid over the pixels of the full upright photo, so that crop and quarter turns
//! leave it on what the photo shows, and lens geometry bends it with the photo. It is the last stage, after the
//! vignette.
//!
//! Two octaves, with cells `c` and `c/2` in pixels of the full photo, are mixed by the roughness. An octave whose cell is
//! smaller than a pixel of the buffer is drawn with one value for each pixel and as much weaker as the mean over that
//! pixel would be.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::geometry::Positions;
use super::render::{for_each_band, premultiply, unpremultiply};
use super::wide::RUN_PIXELS;
use super::{GRAIN_ROUGHNESS_DEFAULT, GRAIN_SIZE_DEFAULT, Grain, RenderScale};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// The long side of the photo holds this many cells of the smallest size.
const CELLS_PER_LONG_SIDE: f64 = 6000.0;

/// Levels of the noise at full amount, before the weight by lightness.
const STRENGTH: f64 = 40.0;

/// One lattice of random values.
#[derive(Debug, Clone, Copy)]
struct Octave {
    /// The side of a cell in pixels of the full photo.
    cell: f64,
    /// Half a pixel where the cell is one pixel of the buffer: its pixels then lie on the lattice points.
    shift: f64,
    weight: f64,
    /// The seed of this lattice.
    base: u32,
}

/// What the grain of one photo needs on a buffer of one scale.
#[derive(Debug)]
pub(super) struct GrainMap {
    octaves: [Octave; 2],
    strength: f64,
    /// Pixels of the buffer per pixel of the full photo.
    scale: f64,
}

impl GrainMap {
    /// Of a `width` x `height` source at `scale`; `None` when `grain` draws nothing.
    pub(super) fn of(grain: &Grain, width: i32, height: i32, scale: RenderScale) -> Option<Self> {
        let grain = grain.clamped();
        if grain.amount == 0 || scale.is_off() {
            return None;
        }
        let scale = scale.factor();
        let long_side = f64::from(width.max(height)) / scale;
        let size = f64::from(i32::from(grain.size) + GRAIN_SIZE_DEFAULT) / 100.0;
        let cell = (long_side / CELLS_PER_LONG_SIDE * (1.0 + 5.0 * size)).max(1.0);
        let rough = f64::from(i32::from(grain.roughness) + GRAIN_ROUGHNESS_DEFAULT) / 100.0;
        let norm = ((1.0 - rough) * (1.0 - rough) + rough * rough).sqrt();
        // A seed is not negative.
        let seed = grain.seed.unsigned_abs();
        let octave = |number: u32, cell: f64, weight: f64| {
            let base = fmix32(seed.wrapping_add(0x9E37_79B9_u32.wrapping_mul(number)));
            if cell * scale < 1.0 {
                Octave {
                    cell: 1.0 / scale,
                    shift: 0.5,
                    weight: weight * cell * scale,
                    base,
                }
            } else {
                Octave {
                    cell,
                    shift: 0.0,
                    weight,
                    base,
                }
            }
        };
        Some(Self {
            octaves: [
                octave(1, cell, (1.0 - rough) / norm),
                octave(2, cell / 2.0, rough / norm),
            ],
            strength: STRENGTH * f64::from(grain.amount) / 100.0,
            scale,
        })
    }

    /// Draws over `buffer`, whose pixels lie at `positions` in the source. After a cancel some rows are left as they
    /// were.
    pub(super) fn apply(
        &self,
        buffer: &mut PixelBuffer,
        positions: Positions,
        cancel: &CancelToken,
    ) -> Result<(), PixelBufferError> {
        let layout = buffer.layout();
        let width = usize::try_from(buffer.width()).unwrap_or(0);
        let stride = usize::try_from(buffer.stride()).unwrap_or(0);
        let pixels = i64::from(buffer.width()) * i64::from(buffer.height());
        for_each_band(buffer.bytes_mut()?, stride, pixels, cancel, |first_row, band| {
            // `chunks_exact_mut(0)` panics.
            if stride == 0 {
                return;
            }
            let (mut across, mut down) = ([0.0; RUN_PIXELS], [0.0; RUN_PIXELS]);
            for (y, row) in (first_row..).zip(band.chunks_exact_mut(stride)) {
                let at = positions.run(0, y);
                // Without the padding of the row.
                let end = row.len().min(width.saturating_mul(PIXEL));
                for (part, run) in row[..end].chunks_mut(RUN_PIXELS * PIXEL).enumerate() {
                    let count = run.len() / PIXEL;
                    let (across, down) = (&mut across[..count], &mut down[..count]);
                    at.fill(part * RUN_PIXELS, across, down);
                    for ((pixel, &x), &y) in run.chunks_exact_mut(PIXEL).zip(across.iter()).zip(down.iter()) {
                        self.paint(layout, x, y, pixel);
                    }
                }
            }
        });
        Ok(())
    }

    /// One pixel that lies at `(x, y)` of the source.
    fn paint(&self, layout: PixelLayout, x: f64, y: f64, pixel: &mut [u8]) {
        let alpha = match layout {
            PixelLayout::Bgr32 => 255,
            PixelLayout::Pbgra32 => pixel[3],
        };
        if alpha == 0 {
            return;
        }
        let mut bgr = [pixel[0], pixel[1], pixel[2]];
        if alpha != 255 {
            bgr = bgr.map(|colour| unpremultiply(colour, alpha));
        }
        let delta = self.delta(x, y, bgr);
        let mut bgr = bgr.map(|colour| u8::try_from((i32::from(colour) + delta).clamp(0, 255)).unwrap_or(colour));
        if alpha != 255 {
            bgr = bgr.map(|colour| premultiply(colour, alpha));
        }
        pixel[..3].copy_from_slice(&bgr);
    }

    /// The levels added to each channel of the pixel `bgr` at `(x, y)` of the source: most in the middle tones.
    fn delta(&self, x: f64, y: f64, [blue, green, red]: [u8; 3]) -> i32 {
        let full = |position: f64| (position + 0.5) / self.scale - 0.5;
        let (x, y) = (full(x), full(y));
        let noise: f64 = self
            .octaves
            .iter()
            .map(|octave| octave.weight * octave.value(x, y))
            .sum();
        let luma = (54 * u32::from(red) + 183 * u32::from(green) + 19 * u32::from(blue) + 128) >> 8;
        let light = f64::from(luma) / 255.0;
        // At most a few dozen levels.
        (self.strength * (0.25 + 3.0 * light * (1.0 - light)) * noise).round() as i32
    }
}

impl Octave {
    /// The smoothed noise, `-1..=1`, at `(x, y)` of the full photo.
    fn value(&self, x: f64, y: f64) -> f64 {
        let across = (x + self.shift) / self.cell - self.shift;
        let down = (y + self.shift) / self.cell - self.shift;
        let (left, top) = (across.floor(), down.floor());
        let smooth = |t: f64| t * t * (3.0 - 2.0 * t);
        let (across, down) = (smooth(across - left), smooth(down - top));
        // A position left of or above the first pixel wraps to the far end of the lattice.
        let (column, row) = (left as i64 as u32, top as i64 as u32);
        let at = |dx: u32, dy: u32| lattice(self.base, column.wrapping_add(dx), row.wrapping_add(dy));
        let mix = |from: f64, to: f64, share: f64| from + (to - from) * share;
        mix(mix(at(0, 0), at(1, 0), across), mix(at(0, 1), at(1, 1), across), down)
    }
}

/// The value of one lattice point, `-1..=1`.
fn lattice(base: u32, column: u32, row: u32) -> f64 {
    // Wrapping on purpose: only the bits are mixed.
    let key = base.wrapping_add(column.wrapping_mul(0x9E37_79B1)) ^ row.wrapping_mul(0x5851_F42D);
    f64::from(fmix32(key)) / f64::from(u32::MAX) * 2.0 - 1.0
}

/// The finaliser of MurmurHash3 (public domain); its products wrap by design.
fn fmix32(mut hash: u32) -> u32 {
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85EB_CA6B);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xC2B2_AE35);
    hash ^ (hash >> 16)
}
