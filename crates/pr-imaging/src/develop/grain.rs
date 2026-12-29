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
        // Where no row changes the `x` of a column, what follows from it is worked out once. Else this is empty.
        let columns: Vec<[Term; 2]> = if positions.columns_fixed() {
            let at = positions.run(0, 0);
            (0..width).map(|index| self.terms(at.at(index).0)).collect()
        } else {
            Vec::new()
        };
        for_each_band(buffer.bytes_mut()?, stride, pixels, cancel, |first_row, band| {
            // `chunks_exact_mut(0)` panics.
            if stride == 0 {
                return;
            }
            let (mut across, mut down) = ([0.0; RUN_PIXELS], [0.0; RUN_PIXELS]);
            let mut cursor = Cursor::default();
            for (y, row) in (first_row..).zip(band.chunks_exact_mut(stride)) {
                let at = positions.run(0, y);
                // Without the padding of the row.
                let end = row.len().min(width.saturating_mul(PIXEL));
                for (part, run) in row[..end].chunks_mut(RUN_PIXELS * PIXEL).enumerate() {
                    let count = run.len() / PIXEL;
                    let (across, down) = (&mut across[..count], &mut down[..count]);
                    let first = part * RUN_PIXELS;
                    at.fill(first, across, down);
                    let pixels = run.chunks_exact_mut(PIXEL).zip(across.iter()).zip(down.iter());
                    for (index, ((pixel, &x), &y)) in (first..).zip(pixels) {
                        let terms = columns.get(index).copied().unwrap_or_else(|| self.terms(x));
                        self.paint(layout, &mut cursor, terms, y, pixel);
                    }
                }
            }
        });
        Ok(())
    }

    /// What the noise of both octaves takes from one coordinate of a position in the source.
    fn terms(&self, position: f64) -> [Term; 2] {
        let full = (position + 0.5) / self.scale - 0.5;
        self.octaves.map(|octave| octave.term(full))
    }

    /// One pixel whose `x` in the source gave `across` and that lies at the `y` of the source.
    fn paint(&self, layout: PixelLayout, cursor: &mut Cursor, across: [Term; 2], y: f64, pixel: &mut [u8]) {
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
        let delta = self.delta(cursor, across, y, bgr);
        let mut bgr = bgr.map(|colour| u8::try_from((i32::from(colour) + delta).clamp(0, 255)).unwrap_or(colour));
        if alpha != 255 {
            bgr = bgr.map(|colour| premultiply(colour, alpha));
        }
        pixel[..3].copy_from_slice(&bgr);
    }

    /// The levels added to each channel of the pixel `bgr`, placed as for [`GrainMap::paint`]: most in the middle tones.
    fn delta(&self, cursor: &mut Cursor, across: [Term; 2], y: f64, [blue, green, red]: [u8; 3]) -> i32 {
        if cursor.y != Some(y.to_bits()) {
            cursor.y = Some(y.to_bits());
            cursor.down = self.terms(y);
        }
        let octaves = self
            .octaves
            .iter()
            .zip(across)
            .zip(cursor.down)
            .zip(&mut cursor.corners);
        let noise: f64 = octaves
            .map(|(((octave, across), down), corners)| octave.weight * octave.value(across, down, corners))
            .sum();
        let luma = (54 * u32::from(red) + 183 * u32::from(green) + 19 * u32::from(blue) + 128) >> 8;
        let light = f64::from(luma) / 255.0;
        // At most a few dozen levels.
        (self.strength * (0.25 + 3.0 * light * (1.0 - light)) * noise).round() as i32
    }
}

/// One coordinate in the lattice of one octave: the cell it is in, and how far into it after smoothing.
#[derive(Debug, Clone, Copy, Default)]
struct Term {
    cell: u32,
    share: f64,
}

/// The values at the four corners of one cell.
#[derive(Debug, Clone, Copy)]
struct Corners {
    column: u32,
    row: u32,
    values: [f64; 4],
}

/// What one pixel leaves for the next one of its thread.
#[derive(Debug, Default)]
struct Cursor {
    /// The bits of the `y` that `down` belongs to.
    y: Option<u64>,
    down: [Term; 2],
    corners: [Option<Corners>; 2],
}

impl Octave {
    /// Of the coordinate `position` of the full photo.
    fn term(&self, position: f64) -> Term {
        let at = (position + self.shift) / self.cell - self.shift;
        let low = at.floor();
        let t = at - low;
        Term {
            // A position left of or above the first pixel wraps to the far end of the lattice.
            cell: low as i64 as u32,
            share: t * t * (3.0 - 2.0 * t),
        }
    }

    /// The smoothed noise, `-1..=1`, where `across` and `down` meet. `kept` holds the corners of the last cell.
    fn value(&self, across: Term, down: Term, kept: &mut Option<Corners>) -> f64 {
        let (column, row) = (across.cell, down.cell);
        let corners = match *kept {
            Some(corners) if corners.column == column && corners.row == row => corners,
            _ => {
                let at = |dx: u32, dy: u32| lattice(self.base, column.wrapping_add(dx), row.wrapping_add(dy));
                let values = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
                *kept.insert(Corners { column, row, values })
            }
        };
        let [top_left, top_right, bottom_left, bottom_right] = corners.values;
        let mix = |from: f64, to: f64, share: f64| from + (to - from) * share;
        mix(
            mix(top_left, top_right, across.share),
            mix(bottom_left, bottom_right, across.share),
            down.share,
        )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::develop::{CropRect, Geometry, Perspective};

    /// The noise of one octave as first written, with nothing kept from pixel to pixel.
    fn plain_value(octave: &Octave, x: f64, y: f64) -> f64 {
        let across = (x + octave.shift) / octave.cell - octave.shift;
        let down = (y + octave.shift) / octave.cell - octave.shift;
        let (left, top) = (across.floor(), down.floor());
        let smooth = |t: f64| t * t * (3.0 - 2.0 * t);
        let (across, down) = (smooth(across - left), smooth(down - top));
        let (column, row) = (left as i64 as u32, top as i64 as u32);
        let at = |dx: u32, dy: u32| lattice(octave.base, column.wrapping_add(dx), row.wrapping_add(dy));
        let mix = |from: f64, to: f64, share: f64| from + (to - from) * share;
        mix(mix(at(0, 0), at(1, 0), across), mix(at(0, 1), at(1, 1), across), down)
    }

    #[test]
    fn what_is_kept_between_pixels_changes_no_byte() {
        let (width, height) = (301, 207);
        let straight = |turns, straighten, vertical| Geometry {
            turns,
            straighten,
            perspective: Perspective {
                vertical,
                ..Perspective::default()
            },
        };
        let shapes = [
            straight(0, 0, 0),
            straight(1, 0, 0),
            straight(2, 0, 0),
            straight(3, 0, 0),
            straight(0, 350, 0),
            straight(0, 0, 40),
        ];
        let rect = CropRect {
            x: 7,
            y: 11,
            width: 250,
            height: 180,
        };
        for (shape, size) in shapes
            .into_iter()
            .flat_map(|shape| [(shape, -100), (shape, 0), (shape, 100)])
        {
            for (layout, scale) in [
                (PixelLayout::Bgr32, RenderScale::FULL),
                (PixelLayout::Pbgra32, RenderScale::of((3, 3), (10, 10))),
            ] {
                let grain = Grain {
                    amount: 80,
                    size,
                    ..Grain::default()
                };
                let map = GrainMap::of(&grain, width, height, scale).unwrap();
                let positions = Positions::of(width, height, rect, shape);
                let mut buffer = PixelBuffer::allocate(rect.width, rect.height, layout).unwrap();
                for (index, byte) in buffer.bytes_mut().unwrap().iter_mut().enumerate() {
                    *byte = (index % 251) as u8;
                }
                let stride = usize::try_from(buffer.stride()).unwrap();
                let mut expected = buffer.bytes().unwrap().to_vec();
                for (y, row) in expected.chunks_exact_mut(stride).enumerate() {
                    for (x, pixel) in row.chunks_exact_mut(PIXEL).enumerate() {
                        let alpha = if layout == PixelLayout::Pbgra32 { pixel[3] } else { 255 };
                        if alpha == 0 {
                            continue;
                        }
                        let full = |position: f64| (position + 0.5) / map.scale - 0.5;
                        let (at_x, at_y) = positions.run(0, y).at(x);
                        let noise: f64 = map
                            .octaves
                            .iter()
                            .map(|octave| octave.weight * plain_value(octave, full(at_x), full(at_y)))
                            .sum();
                        let mut bgr = [pixel[0], pixel[1], pixel[2]];
                        if alpha != 255 {
                            bgr = bgr.map(|colour| unpremultiply(colour, alpha));
                        }
                        let luma =
                            (54 * u32::from(bgr[2]) + 183 * u32::from(bgr[1]) + 19 * u32::from(bgr[0]) + 128) >> 8;
                        let light = f64::from(luma) / 255.0;
                        let delta = (map.strength * (0.25 + 3.0 * light * (1.0 - light)) * noise).round() as i32;
                        for (to, colour) in pixel.iter_mut().zip(bgr) {
                            let colour = (i32::from(colour) + delta).clamp(0, 255) as u8;
                            *to = if alpha != 255 {
                                premultiply(colour, alpha)
                            } else {
                                colour
                            };
                        }
                    }
                }

                map.apply(&mut buffer, positions, &CancelToken::none()).unwrap();

                assert!(buffer.bytes().unwrap() == expected, "{shape:?} size {size} {layout:?}");
            }
        }
    }
}
