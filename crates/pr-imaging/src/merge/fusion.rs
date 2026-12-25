//! Rust-only, no C# counterpart: exposure fusion after Mertens. Each pixel of each frame gets a weight from its
//! contrast, saturation and closeness to mid grey, the weights of a pixel are made to add up to 1, and the Laplacian
//! pyramids of the frames are blended with the Gaussian pyramids of the weights.
//!
//! Pyramid levels 0 to 2 are built in strips of rows with a margin, and the levels from 3 up for the whole picture
//! from what the strips leave at level 3. Frames are warped one at a time into one strip, so no warped full frame is
//! held. The strips and the number of threads do not change a byte of the result.

use std::fmt;

use pr_core::sync::CancelToken;

use super::align::Homography;
use super::deghost::{self, QUARTER};
use super::filled;
use super::plan::STRIP_ROWS;
use super::pyramid::{Size, Workers, add_expanded, add_laplacian, reduce};
use super::warp::{CoveredArea, Source, covered_area};
use crate::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// Rows above and below a strip that are computed and thrown away.
const MARGIN_ROWS: usize = 64;
/// Levels built per strip; this one is also the first of the whole picture.
const LOW_LEVEL: usize = 3;
/// Strips start on multiples of this, so their pyramid grids are those of the whole picture.
const ALIGN: usize = 1 << LOW_LEVEL;
/// Image channels, which are blended one by one.
const CHANNELS: usize = 3;
/// Planes kept per frame at the low level: the channels and the weight.
const LOW_PLANES: usize = CHANNELS + 1;

/// One photo of the blend.
#[derive(Debug, Clone, Copy)]
pub struct FuseFrame<'a> {
    pub pixels: &'a PixelBuffer,
    /// Carries a point of the first frame to this one, as [`super::align::align`] gives it.
    pub homography: Homography,
}

/// What is blended and how the work is cut up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FuseOptions {
    /// Rows of the result made per strip, without the margins; rounded up to a multiple of 8. The memory plan of
    /// [`super::plan`] counts on the default or less. It does not change the result.
    pub strip_rows: usize,
    /// Threads; 0 takes one per processor. It does not change the result.
    pub threads: usize,
    /// Reduces moving things: where [`deghost`] finds that a frame differs from the first one, that frame gets no
    /// weight. Movement inside areas clipped in the first frame is not found.
    pub deghost: bool,
}

impl Default for FuseOptions {
    fn default() -> Self {
        Self {
            strip_rows: STRIP_ROWS as usize - 2 * MARGIN_ROWS,
            threads: 0,
            deghost: false,
        }
    }
}

/// The blended picture.
#[derive(Debug)]
pub struct Fusion {
    /// Opaque [`PixelLayout::Bgr32`], of the size of `area`.
    pub pixels: PixelBuffer,
    /// Where the picture lies in the first frame: what every frame covers.
    pub area: CoveredArea,
}

/// Why there is no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FuseError {
    /// Fewer than two photos.
    TooFewFrames,
    /// No part of the first photo is covered by all the others.
    NoOverlap,
    /// A working buffer could not be allocated.
    OutOfMemory,
    Canceled,
    Pixels(PixelBufferError),
}

impl fmt::Display for FuseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewFrames => f.write_str("Blending needs at least two photos."),
            Self::NoOverlap => f.write_str("The photos have no part in common."),
            Self::OutOfMemory => f.write_str("There is not enough memory to blend the photos."),
            Self::Canceled => f.write_str("Blending was canceled."),
            Self::Pixels(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for FuseError {}

impl From<PixelBufferError> for FuseError {
    fn from(error: PixelBufferError) -> Self {
        Self::Pixels(error)
    }
}

/// Blends `frames` over the part of the first one that all of them cover. `progress` gets the number of strips done and
/// their total after each one; the picture is gone through twice, and once more before that with
/// [`FuseOptions::deghost`]. `cancel` is looked at before every frame of every strip.
///
/// # Errors
/// See [`FuseError`].
pub fn fuse(
    frames: &[FuseFrame<'_>],
    options: &FuseOptions,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Fusion, FuseError> {
    let first = frames
        .first()
        .filter(|_| frames.len() >= 2)
        .ok_or(FuseError::TooFewFrames)?;
    let reference = Source::new(first.pixels)?;
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(frames.len())
        .map_err(|_| FuseError::OutOfMemory)?;
    for frame in frames {
        sources.push((Source::new(frame.pixels)?, frame.homography));
    }
    let shapes: Vec<(Homography, usize, usize)> = sources
        .iter()
        .map(|(source, homography)| (*homography, source.width, source.height))
        .collect();
    let area = covered_area(reference.width, reference.height, &shapes)?;
    let layout = Layout::new(area, options.strip_rows);
    let threads = match options.threads {
        0 => std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
        threads => threads,
    };
    let mut workers = Workers::new(threads, area.width).ok_or(FuseError::OutOfMemory)?;
    let mut strips = StripBuffers::new(Size {
        width: area.width,
        height: layout.max_rows,
    })?;
    let low_size = Size {
        width: area.width,
        height: area.height,
    }
    .reduced()
    .reduced()
    .reduced();
    let low_len = low_size.len();
    let low_total = low_len
        .checked_mul(LOW_PLANES)
        .and_then(|len| len.checked_mul(sources.len()))
        .ok_or(FuseError::OutOfMemory)?;
    let mut low = zeroed::<f32>(low_total)?;
    let passes = if options.deghost { 3 } else { 2 };
    let total = layout.count * passes;
    let masks = if options.deghost {
        strips.motion_masks(&sources, area, layout, cancel, &mut workers, &mut |done| {
            progress(done, total);
        })?
    } else {
        Vec::new()
    };
    // Steps the mask pass took.
    let before = total - layout.count * 2;

    // First pass: what each frame and its weight look like at the low level.
    for index in 0..layout.count {
        let strip = layout.strip(index);
        strips.add_weights(&sources, &masks, area, strip, cancel, &mut workers)?;
        let planes = low.chunks_exact_mut(low_len * LOW_PLANES);
        for (number, (frame, planes)) in sources.iter().zip(planes).enumerate() {
            check(cancel)?;
            strips.weigh(frame, mask_of(&masks, number), area, strip, &mut workers);
            strips.keep_low(strip, low_len, planes, &mut workers);
        }
        progress(before + index + 1, total);
    }
    check(cancel)?;
    let base = blend_low(&low, low_size, &mut workers)?;
    drop(low);

    // Second pass: levels 0 to 2 on top of the blended low level.
    let width = i32::try_from(area.width).unwrap_or(i32::MAX);
    let height = i32::try_from(area.height).unwrap_or(i32::MAX);
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32)?;
    strips.reserve_sums()?;
    for index in 0..layout.count {
        let strip = layout.strip(index);
        strips.add_weights(&sources, &masks, area, strip, cancel, &mut workers)?;
        strips.clear_sums(strip);
        for (number, frame) in sources.iter().enumerate() {
            check(cancel)?;
            strips.weigh(frame, mask_of(&masks, number), area, strip, &mut workers);
            strips.add_details(strip, &mut workers);
        }
        let target = pixels.bytes_mut()?;
        let row = area.width * 4;
        let rows = target
            .get_mut(strip.core_top * row..strip.core_end * row)
            .ok_or(FuseError::Pixels(PixelBufferError::Disposed))?;
        strips.collapse(strip, &base, low_size, rows, &mut workers);
        progress(before + layout.count + index + 1, total);
    }
    check(cancel)?;
    Ok(Fusion { pixels, area })
}

fn check(cancel: &CancelToken) -> Result<(), FuseError> {
    if cancel.is_canceled() {
        Err(FuseError::Canceled)
    } else {
        Ok(())
    }
}

/// The marks of frame `number` among those of the frames after the first, which is never left out.
fn mask_of(masks: &[Vec<bool>], number: usize) -> Option<&[bool]> {
    number.checked_sub(1).and_then(|at| masks.get(at)).map(Vec::as_slice)
}

/// `len` default values; an allocation failure is an error, not an abort.
fn zeroed<T: Clone + Default>(len: usize) -> Result<Vec<T>, FuseError> {
    filled(len, T::default()).map_err(|_| FuseError::OutOfMemory)
}

/// How the rows of the picture are cut into strips.
#[derive(Debug, Clone, Copy)]
struct Layout {
    width: usize,
    height: usize,
    core: usize,
    count: usize,
    max_rows: usize,
}

/// One strip, in rows of the picture.
#[derive(Debug, Clone, Copy)]
struct Strip {
    width: usize,
    /// First row computed, with the margin.
    top: usize,
    rows: usize,
    /// The rows this strip writes.
    core_top: usize,
    core_end: usize,
}

impl Layout {
    fn new(area: CoveredArea, strip_rows: usize) -> Self {
        let core = strip_rows.min(area.height).max(1).next_multiple_of(ALIGN);
        Self {
            width: area.width,
            height: area.height,
            core,
            count: area.height.div_ceil(core),
            max_rows: area.height.min(core.saturating_add(2 * MARGIN_ROWS)),
        }
    }

    fn strip(self, index: usize) -> Strip {
        let core_top = index * self.core;
        let core_end = core_top.saturating_add(self.core).min(self.height);
        let top = core_top.saturating_sub(MARGIN_ROWS);
        Strip {
            width: self.width,
            top,
            rows: core_end.saturating_add(MARGIN_ROWS).min(self.height) - top,
            core_top,
            core_end,
        }
    }
}

impl Strip {
    /// The sizes of the strip from level 0 to the low level.
    fn sizes(self) -> [Size; LOW_LEVEL + 1] {
        let full = Size {
            width: self.width,
            height: self.rows,
        };
        let half = full.reduced();
        let quarter = half.reduced();
        [full, half, quarter, quarter.reduced()]
    }
}

/// The working buffers of one strip, sized for the highest one.
struct StripBuffers {
    /// One warped frame.
    warped: Vec<u8>,
    /// The sum of the weights of all frames.
    total: Vec<f32>,
    /// The pyramid of the normalised weight of one frame.
    weight: [Vec<f32>; LOW_LEVEL + 1],
    /// The pyramid of one channel of one frame.
    image: [Vec<f32>; LOW_LEVEL + 1],
    /// The blended details of levels 0 to 2, channel after channel; empty until [`StripBuffers::reserve_sums`].
    sums: [Vec<f32>; LOW_LEVEL],
    max: Size,
    /// `exp(-(c - 0.5)^2 / 0.08)` of every byte `c`.
    exposedness: [f32; 256],
}

impl StripBuffers {
    fn new(max: Size) -> Result<Self, FuseError> {
        let half = max.reduced();
        let quarter = half.reduced();
        let sizes = [max, half, quarter, quarter.reduced()];
        let pyramid = || -> Result<[Vec<f32>; LOW_LEVEL + 1], FuseError> {
            let [a, b, c, d] = sizes.map(Size::len);
            Ok([zeroed(a)?, zeroed(b)?, zeroed(c)?, zeroed(d)?])
        };
        let mut exposedness = [0.0_f32; 256];
        for (value, entry) in (0_u8..=255).zip(&mut exposedness) {
            let offset = f32::from(value) / 255.0 - 0.5;
            *entry = (-offset * offset / 0.08).exp();
        }
        Ok(Self {
            warped: zeroed(max.len().checked_mul(4).ok_or(FuseError::OutOfMemory)?)?,
            total: zeroed(max.len())?,
            weight: pyramid()?,
            image: pyramid()?,
            sums: [Vec::new(), Vec::new(), Vec::new()],
            max,
            exposedness,
        })
    }

    fn reserve_sums(&mut self) -> Result<(), FuseError> {
        let mut size = self.max;
        for sum in &mut self.sums {
            *sum = zeroed(size.len().checked_mul(CHANNELS).ok_or(FuseError::OutOfMemory)?)?;
            size = size.reduced();
        }
        Ok(())
    }

    fn clear_sums(&mut self, strip: Strip) {
        for (sum, size) in self.sums.iter_mut().zip(strip.sizes()) {
            sum[..size.len() * CHANNELS].fill(0.0);
        }
    }

    /// Warps the frame into the strip.
    fn warp(
        &mut self,
        (source, homography): &(Source<'_>, Homography),
        area: CoveredArea,
        strip: Strip,
        workers: &mut Workers,
    ) {
        let len = strip.sizes()[0].len() * 4;
        source.warp(homography, area, strip.top, &mut self.warped[..len], workers);
    }

    /// Where every frame after the first one moved against it, in blocks of the whole picture; `step` gets the number
    /// of strips done.
    fn motion_masks(
        &mut self,
        frames: &[(Source<'_>, Homography)],
        area: CoveredArea,
        layout: Layout,
        cancel: &CancelToken,
        workers: &mut Workers,
        step: &mut dyn FnMut(usize),
    ) -> Result<Vec<Vec<bool>>, FuseError> {
        let width = area.width.div_ceil(QUARTER);
        let len = width * area.height.div_ceil(QUARTER);
        let mut means = Vec::new();
        means
            .try_reserve_exact(frames.len())
            .map_err(|_| FuseError::OutOfMemory)?;
        for _ in frames {
            means.push(zeroed::<[u8; 3]>(len)?);
        }
        for index in 0..layout.count {
            let strip = layout.strip(index);
            // Strips start on multiples of `ALIGN`, so on whole blocks.
            let bytes = area.width * 4 * (strip.core_end - strip.core_top);
            let from = strip.core_top / QUARTER * width;
            for ((source, homography), plane) in frames.iter().zip(&mut means) {
                check(cancel)?;
                source.warp(homography, area, strip.core_top, &mut self.warped[..bytes], workers);
                deghost::block_means(&self.warped[..bytes], area.width, &mut plane[from..]);
            }
            step(index + 1);
        }
        let mut masks = Vec::new();
        masks
            .try_reserve_exact(frames.len())
            .map_err(|_| FuseError::OutOfMemory)?;
        if let Some((reference, others)) = means.split_first() {
            for other in others {
                check(cancel)?;
                masks.push(deghost::moving(reference, other, width)?);
            }
        }
        Ok(masks)
    }

    /// The weight of every pixel of the warped frame, into level 0 of the weight pyramid; 0 where `mask` marks the
    /// block of the pixel.
    fn raw_weights(&mut self, strip: Strip, mask: Option<&[bool]>, workers: &mut Workers) {
        let size = strip.sizes()[0];
        let warped = &self.warped[..size.len() * 4];
        let exposedness = &self.exposedness;
        workers.rows(&mut self.weight[0][..size.len()], size.width, |y, out, _| {
            let grey = |x: usize, y: usize| {
                let pixel = &warped[(y * size.width + x) * 4..];
                // Rec. 709 in integers, as the alignment reads it.
                (19 * i32::from(pixel[0]) + 183 * i32::from(pixel[1]) + 54 * i32::from(pixel[2]) + 128) >> 8
            };
            let (above, below) = (y.saturating_sub(1), (y + 1).min(size.height - 1));
            for (x, value) in out.iter_mut().enumerate() {
                let (left, right) = (x.saturating_sub(1), (x + 1).min(size.width - 1));
                let edge = 4 * grey(x, y) - grey(left, y) - grey(right, y) - grey(x, above) - grey(x, below);
                let contrast = edge.abs() as f32 / 255.0;
                let pixel = &warped[(y * size.width + x) * 4..];
                let colour = [pixel[0], pixel[1], pixel[2]];
                let [b, g, r] = colour.map(|channel| f32::from(channel) / 255.0);
                let mean = (b + g + r) / 3.0;
                let spread = (b - mean) * (b - mean) + (g - mean) * (g - mean) + (r - mean) * (r - mean);
                let saturation = (spread / 3.0).sqrt();
                let [eb, eg, er] = colour.map(|channel| exposedness[usize::from(channel)]);
                *value = (contrast + 0.01) * (saturation + 0.01) * (eb * eg * er) + 1e-6;
            }
            if let Some(mask) = mask {
                let blocks = size.width.div_ceil(QUARTER);
                let marks = &mask[(strip.top + y) / QUARTER * blocks..][..blocks];
                for (x, value) in out.iter_mut().enumerate() {
                    if marks[x / QUARTER] {
                        *value = 0.0;
                    }
                }
            }
        });
    }

    /// The first run over the frames of a strip: what their weights add up to.
    fn add_weights(
        &mut self,
        frames: &[(Source<'_>, Homography)],
        masks: &[Vec<bool>],
        area: CoveredArea,
        strip: Strip,
        cancel: &CancelToken,
        workers: &mut Workers,
    ) -> Result<(), FuseError> {
        let size = strip.sizes()[0];
        self.total[..size.len()].fill(0.0);
        for (number, frame) in frames.iter().enumerate() {
            check(cancel)?;
            self.warp(frame, area, strip, workers);
            self.raw_weights(strip, mask_of(masks, number), workers);
            let weight = &self.weight[0];
            workers.rows(&mut self.total[..size.len()], size.width, |y, out, _| {
                for (total, value) in out.iter_mut().zip(&weight[y * size.width..]) {
                    *total += value;
                }
            });
        }
        Ok(())
    }

    /// The warped frame and the pyramid of its share of the weight.
    fn weigh(
        &mut self,
        frame: &(Source<'_>, Homography),
        mask: Option<&[bool]>,
        area: CoveredArea,
        strip: Strip,
        workers: &mut Workers,
    ) {
        self.warp(frame, area, strip, workers);
        self.raw_weights(strip, mask, workers);
        let sizes = strip.sizes();
        let total = &self.total;
        workers.rows(&mut self.weight[0][..sizes[0].len()], sizes[0].width, |y, out, _| {
            for (value, total) in out.iter_mut().zip(&total[y * sizes[0].width..]) {
                *value /= total;
            }
        });
        build(&mut self.weight, sizes, workers);
    }

    /// The pyramid of one channel of the warped frame.
    fn channel(&mut self, strip: Strip, channel: usize, workers: &mut Workers) {
        let sizes = strip.sizes();
        let warped = &self.warped;
        workers.rows(&mut self.image[0][..sizes[0].len()], sizes[0].width, |y, out, _| {
            let start = y * sizes[0].width * 4 + channel;
            for (value, &byte) in out.iter_mut().zip(warped[start..].iter().step_by(4)) {
                *value = f32::from(byte);
            }
        });
        build(&mut self.image, sizes, workers);
    }

    /// Copies the low level of the rows the strip owns into the planes of the frame.
    fn keep_low(&mut self, strip: Strip, low_len: usize, planes: &mut [f32], workers: &mut Workers) {
        let size = strip.sizes()[LOW_LEVEL];
        let first = strip.core_top / ALIGN;
        let count = (strip.core_end.div_ceil(ALIGN) - first) * size.width;
        let from = (first - strip.top / ALIGN) * size.width;
        let to = first * size.width;
        for (index, plane) in planes.chunks_exact_mut(low_len).enumerate() {
            let source = if index < CHANNELS {
                self.channel(strip, index, workers);
                &self.image[LOW_LEVEL]
            } else {
                &self.weight[LOW_LEVEL]
            };
            plane[to..to + count].copy_from_slice(&source[from..from + count]);
        }
    }

    /// Adds what the frame has at levels 0 to 2, weighted.
    fn add_details(&mut self, strip: Strip, workers: &mut Workers) {
        let sizes = strip.sizes();
        for channel in 0..CHANNELS {
            self.channel(strip, channel, workers);
            for (level, sum) in self.sums.iter_mut().enumerate() {
                let len = sizes[level].len();
                add_laplacian(
                    &mut sum[channel * len..(channel + 1) * len],
                    sizes[level],
                    &self.image[level][..len],
                    &self.image[level + 1][..sizes[level + 1].len()],
                    &self.weight[level][..len],
                    workers,
                );
            }
        }
    }

    /// Puts the levels together over the blended low level and writes the rows the strip owns into `target`.
    fn collapse(&mut self, strip: Strip, base: &[f32], low: Size, target: &mut [u8], workers: &mut Workers) {
        let sizes = strip.sizes();
        let coarse = sizes[LOW_LEVEL].len();
        let start = strip.top / ALIGN * low.width;
        for channel in 0..CHANNELS {
            let [fine, middle, high] = &mut self.sums;
            let [s0, s1, s2, _] = sizes;
            let of = |size: Size| channel * size.len()..(channel + 1) * size.len();
            let blended = &base[channel * low.len()..][start..start + coarse];
            add_expanded(&mut high[of(s2)], s2, blended, workers);
            add_expanded(&mut middle[of(s1)], s1, &high[of(s2)], workers);
            add_expanded(&mut fine[of(s0)], s0, &middle[of(s1)], workers);
        }
        let size = sizes[0];
        let fine = &self.sums[0];
        let skipped = strip.core_top - strip.top;
        workers.rows(target, size.width * 4, |y, out, _| {
            let at = (skipped + y) * size.width;
            for (x, pixel) in out.chunks_exact_mut(4).enumerate() {
                for (channel, byte) in pixel.iter_mut().take(CHANNELS).enumerate() {
                    // The conversion saturates, so half a level more rounds to the nearest in `0..=255`.
                    *byte = (fine[channel * size.len() + at + x] + 0.5) as u8;
                }
                pixel[CHANNELS] = 255;
            }
        });
    }
}

/// Levels 1 and up from level 0.
fn build(levels: &mut [Vec<f32>; LOW_LEVEL + 1], sizes: [Size; LOW_LEVEL + 1], workers: &mut Workers) {
    let [a, b, c, d] = levels;
    let [s0, s1, s2, s3] = sizes;
    reduce(&a[..s0.len()], s0, &mut b[..s1.len()], workers);
    reduce(&b[..s1.len()], s1, &mut c[..s2.len()], workers);
    reduce(&c[..s2.len()], s2, &mut d[..s3.len()], workers);
}

/// The levels from the low one up, of the whole picture: blends the planes the strips kept and returns the result at the
/// low level, channel after channel.
fn blend_low(low: &[f32], size: Size, workers: &mut Workers) -> Result<Vec<f32>, FuseError> {
    let mut sizes = vec![size];
    let mut top = size;
    while top.width > 1 && top.height > 1 {
        top = top.reduced();
        sizes.push(top);
    }
    let mut sums = Vec::with_capacity(sizes.len());
    for level in &sizes {
        sums.push(zeroed::<f32>(level.len() * CHANNELS)?);
    }
    let next = size.reduced().len();
    let mut image = zeroed::<f32>(size.len())?;
    let mut image_up = zeroed::<f32>(next)?;
    let mut weight = zeroed::<f32>(size.len())?;
    let mut weight_up = zeroed::<f32>(next)?;
    for planes in low.chunks_exact(size.len() * LOW_PLANES) {
        for channel in 0..CHANNELS {
            image.copy_from_slice(&planes[channel * size.len()..(channel + 1) * size.len()]);
            weight.copy_from_slice(&planes[CHANNELS * size.len()..]);
            for (index, (&level, sum)) in sizes.iter().zip(&mut sums).enumerate() {
                let len = level.len();
                let sum = &mut sum[channel * len..(channel + 1) * len];
                if index + 1 == sizes.len() {
                    for ((total, value), weight) in sum.iter_mut().zip(&image).zip(&weight) {
                        *total += value * weight;
                    }
                } else {
                    let up = level.reduced().len();
                    reduce(&image[..len], level, &mut image_up[..up], workers);
                    reduce(&weight[..len], level, &mut weight_up[..up], workers);
                    add_laplacian(sum, level, &image[..len], &image_up[..up], &weight[..len], workers);
                    image[..up].copy_from_slice(&image_up[..up]);
                    weight[..up].copy_from_slice(&weight_up[..up]);
                }
            }
        }
    }
    for index in (0..sizes.len().saturating_sub(1)).rev() {
        let (lower, upper) = sums.split_at_mut(index + 1);
        let (level, up) = (sizes[index], sizes[index + 1]);
        for channel in 0..CHANNELS {
            add_expanded(
                &mut lower[index][channel * level.len()..(channel + 1) * level.len()],
                level,
                &upper[0][channel * up.len()..(channel + 1) * up.len()],
                workers,
            );
        }
    }
    Ok(sums.swap_remove(0))
}
