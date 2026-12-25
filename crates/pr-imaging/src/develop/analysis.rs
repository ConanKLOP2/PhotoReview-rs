//! What a local adjustment knows about the surroundings of each pixel (Rust-only: no C# counterpart). The luma of the whole
//! upright picture is area-averaged to a small plane, and a self-guided filter over that plane gives two more, `a` and `b`,
//! so that `a * Y + b` is the picture around a pixel with its strong edges kept. [`super::presence`] pushes a pixel away
//! from or towards that base.
//!
//! The result depends on the pixels only, never on the number of threads.

use std::fmt;

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelLayout};

use super::render::{for_each_band, unpremultiply};

/// Long side of the planes; a smaller picture is analysed at its own size.
pub const PLANE_LONG_SIDE: usize = 1024;

/// Filter radius in samples when the long side is [`PLANE_LONG_SIDE`]; it shrinks with the plane, to 1 at least.
const RADIUS: usize = 20;

/// Edge threshold of the filter: a variance of 0.01 of the whole range, in levels squared.
const EPSILON: f64 = 0.01 * 255.0 * 255.0;

/// Fixed-point one of the stored `a` (0..1) and `b` (levels).
const A_SCALE: u16 = u16::MAX;
const B_SCALE: u16 = 256;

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

/// The filtered planes of one picture, 4 bytes a sample.
#[derive(Debug, Clone)]
pub struct Analysis {
    width: usize,
    height: usize,
    source_width: i32,
    source_height: i32,
    a: Vec<u16>,
    b: Vec<u16>,
}

impl Analysis {
    /// Analyses `src`, which must be the whole upright picture (never a crop), with the colour of `Pbgra32` pixels
    /// un-premultiplied and a fully transparent pixel taken as black. `cancel` is asked between the passes.
    pub fn of(src: &PixelBuffer, cancel: &CancelToken) -> Result<Self, AnalysisError> {
        let source = Source {
            bytes: src.bytes().map_err(|_| AnalysisError::Disposed)?,
            stride: usize::try_from(src.stride()).unwrap_or(0),
            width: usize::try_from(src.width()).unwrap_or(0),
            height: usize::try_from(src.height()).unwrap_or(0),
            layout: src.layout(),
        };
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

        let mut a = zeroed::<u16>(samples)?;
        let mut b = zeroed::<u16>(samples)?;
        let value = |i: usize| [u64::from(raw_a[i]), u64::from(raw_b[i])];
        for_each_window(width, height, radius, value, |i, sums, count| {
            let [mean_a, mean_b] = sums.map(|sum| u16::try_from((sum + count / 2) / count).unwrap_or(u16::MAX));
            a[i] = mean_a;
            b[i] = mean_b;
        });
        check(cancel)?;

        Ok(Self {
            width,
            height,
            source_width: src.width(),
            source_height: src.height(),
            a,
            b,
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
        (self.a.len() + self.b.len()) * size_of::<u16>()
    }

    /// `a` (0..1) and `b` (levels) at pixel `(x, y)` of the analysed picture, `(0.0, 0.0)` being its first pixel. Read
    /// between the four nearest samples; a position outside is moved to the edge.
    pub(super) fn coefficients(&self, x: f32, y: f32) -> (f32, f32) {
        let place = |at: f32, samples: usize, pixels: i32| {
            let last = samples.saturating_sub(1);
            let at = ((at + 0.5) * samples as f32 / pixels as f32 - 0.5).clamp(0.0, last as f32);
            let low = at as usize;
            (low, (low + 1).min(last), at - low as f32)
        };
        let (left, right, across) = place(x, self.width, self.source_width);
        let (top, bottom, down) = place(y, self.height, self.source_height);
        let read = |plane: &[u16]| {
            let row = |start: usize| {
                let first = f32::from(plane[start + left]);
                first + (f32::from(plane[start + right]) - first) * across
            };
            let upper = row(top * self.width);
            upper + (row(bottom * self.width) - upper) * down
        };
        (read(&self.a) / f32::from(A_SCALE), read(&self.b) / f32::from(B_SCALE))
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
    let long = width.max(height).max(1) as u64;
    let target = long.min(PLANE_LONG_SIDE as u64);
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

/// The `width` x `height` area average of the luma of `source`, by several threads for a large picture.
fn luma_plane(
    source: &Source<'_>,
    width: usize,
    height: usize,
    cancel: &CancelToken,
) -> Result<Vec<u8>, AnalysisError> {
    let mut plane = zeroed::<u8>(width * height)?;
    let pixels = i64::try_from(source.width as u64 * source.height as u64).unwrap_or(i64::MAX);
    for_each_band(&mut plane, width, pixels, cancel, |first_row, band| {
        average_rows(source, width, height, first_row, band);
    });
    // Rows may be missing after a cancel.
    check(cancel)?;
    Ok(plane)
}

/// Fills `band`, whole rows of the `width` x `height` plane starting at `first_row`. Every source pixel counts in proportion
/// to the area it shares with a sample, in integers: in units of `1 / width` of a source pixel across, a pixel is `width`
/// long and a sample `source.width`; the same down.
fn average_rows(source: &Source<'_>, width: usize, height: usize, first_row: usize, band: &mut [u8]) {
    // `chunks_exact_mut(0)` panics.
    if width == 0 || width > PLANE_LONG_SIDE || height == 0 {
        return;
    }
    let (across, down) = (source.width as u64, source.height as u64);
    let (columns, rows) = (width as u64, height as u64);
    let area = (across * down).max(1);
    let mut all = [0u64; PLANE_LONG_SIDE];
    let sums = &mut all[..width];
    for (row, line) in band.chunks_exact_mut(width).enumerate() {
        let top = (first_row + row) as u64 * down;
        let bottom = top + down;
        sums.fill(0);
        for y in top / rows..bottom.div_ceil(rows) {
            let weight = ((y + 1) * rows).min(bottom) - (y * rows).max(top);
            let start = (y as usize).saturating_mul(source.stride);
            let Some(pixels) = source.bytes.get(start..start.saturating_add(source.width * PIXEL)) else {
                return;
            };
            // The sample being filled and how much of it is left.
            let (mut sample, mut room) = (0, across);
            for pixel in pixels.chunks_exact(PIXEL) {
                let value = u64::from(pixel_luma(source.layout, pixel)) * weight;
                if columns < room {
                    sums[sample] += value * columns;
                    room -= columns;
                } else {
                    sums[sample] += value * room;
                    sample += 1;
                    let rest = columns - room;
                    if rest > 0 {
                        sums[sample] += value * rest;
                    }
                    room = across - rest;
                }
            }
        }
        for (to, &sum) in line.iter_mut().zip(sums.iter()) {
            *to = u8::try_from((sum + area / 2) / area).unwrap_or(u8::MAX);
        }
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
    fn a_sample_takes_each_pixel_by_the_area_they_share() {
        let bytes = grey(&[0, 90, 255]);
        let source = Source {
            bytes: &bytes,
            stride: 12,
            width: 3,
            height: 1,
            layout: PixelLayout::Bgr32,
        };
        let mut across = [0u8; 2];
        average_rows(&source, 2, 1, 0, &mut across);
        assert_eq!(across, [30, 200]);

        let source = Source {
            bytes: &bytes,
            stride: 4,
            width: 1,
            height: 3,
            layout: PixelLayout::Bgr32,
        };
        let mut down = [0u8; 2];
        average_rows(&source, 1, 2, 0, &mut down);
        assert_eq!(down, [30, 200]);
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
        let mut alone = vec![0u8; across * down];
        average_rows(&source, across, down, 0, &mut alone);

        assert_eq!(shared, alone);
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
}
