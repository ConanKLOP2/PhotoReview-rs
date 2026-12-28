//! Rust-only (no C# counterpart): the gain map of an HDR JPEG (Ultra HDR, gain per pixel above the normal picture).
//! Pure. See docs/adr/ADR-D-2026-12-28-dng-and-hdr.md.
//!
//! This product includes Gain Map technology under license by Adobe.
//!
//! The gain of a pixel is its scene luminance (1 = white) cut to `1 ..= 2^max_stops`. It comes from the linear sensor
//! data, then goes through the geometry of the look only ([`geometry_only`]): no tone, colour, masks, grain or
//! vignette touches it. [`finish`] stores it as the logarithm, one byte a pixel.

use std::sync::Arc;

use pr_core::edit::blob_store::Blob;
use pr_core::edit::local::{LOCALS_SCALE, Locals, Point, Removal};
use pr_core::edit::recipe::LensRecipe;
use pr_core::sync::CancelToken;

use crate::develop::raw_base::SensorGains;
use crate::develop::render::{LookError, render_look_cancellable};
use crate::develop::{DatabaseProfile, LensProfile, Look, RenderScale};
use crate::pixels::{PixelBuffer, PixelBufferError, PixelLayout};
use crate::raw_linear::LinearImage;

/// The most stops above white a gain map keeps, unless the caller says otherwise.
pub const DEFAULT_MAX_STOPS: f32 = 3.0;

/// Pixels of the photo, each way, per pixel of the plane.
const REDUCTION: usize = 4;

/// Rec. 709 luminance weights of red, green and blue.
const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

/// Linear gains, `1 ..= 2^max_stops`, row by row.
#[derive(Debug, Clone, PartialEq)]
pub struct GainPlane {
    width: i32,
    height: i32,
    max_stops: f32,
    gain: Vec<f32>,
}

/// The gain map as it is stored: `gray / 255 * max_log2` is the base-2 logarithm of the gain.
#[derive(Debug, Clone, PartialEq)]
pub struct GainMap {
    pub gray: Vec<u8>,
    pub width: i32,
    pub height: i32,
    /// 0 when no highlight is above white: there is then nothing to store a map for.
    pub max_log2: f32,
}

/// Why no gain plane was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GainError {
    /// The samples do not fill the size of the picture, or a side is not positive.
    Size,
    Canceled,
    Pixels(PixelBufferError),
}

impl std::fmt::Display for GainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Size => f.write_str("the size of the picture does not fit its data"),
            Self::Canceled => f.write_str("the gain map was canceled"),
            Self::Pixels(error) => std::fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for GainError {}

impl From<PixelBufferError> for GainError {
    fn from(error: PixelBufferError) -> Self {
        Self::Pixels(error)
    }
}

impl From<LookError> for GainError {
    fn from(error: LookError) -> Self {
        match error {
            LookError::Pixels(error) => Self::Pixels(error),
            LookError::Canceled => Self::Canceled,
        }
    }
}

/// `value` of `0..=size` mapped to the matching edge of `0..=other`, rounded down.
fn scaled_down(value: usize, size: usize, other: usize) -> usize {
    // `size` is at least 1 and no product exceeds the pixel count of a picture.
    value * other / size
}

/// The gain of `image` developed with `gains` and `tone_exposure_ev` stops of the tone exposure (without it, raising
/// the exposure would lose highlights), in a plane of a quarter of each side, rounded up. Each pixel of the plane is
/// the mean of the gains, not of the luminances, so that a small light in a dark area still counts.
pub fn scene_gain(
    image: &LinearImage,
    gains: &SensorGains,
    tone_exposure_ev: f64,
    max_stops: f32,
) -> Result<GainPlane, GainError> {
    let width = usize::try_from(image.width).map_err(|_| GainError::Size)?;
    let height = usize::try_from(image.height).map_err(|_| GainError::Size)?;
    let samples = width.checked_mul(height).and_then(|pixels| pixels.checked_mul(3));
    if width == 0 || height == 0 || samples != Some(image.rgb.len()) {
        return Err(GainError::Size);
    }
    let max_stops = if max_stops.is_finite() {
        max_stops.clamp(0.0, 16.0)
    } else {
        0.0
    };
    let limit = f64::from(max_stops).exp2();
    let factor = f64::from(image.scale) * gains.exposure * tone_exposure_ev.exp2() / 65_535.0;
    let weights: [f64; 3] = std::array::from_fn(|channel| LUMA[channel] * gains.rgb[channel] * factor);

    let (out_width, out_height) = (width.div_ceil(REDUCTION), height.div_ceil(REDUCTION));
    let mut gain = Vec::with_capacity(out_width * out_height);
    for row in 0..out_height {
        // Boxes in proportion, so that the plane stretched over the picture lines up with it.
        let top = scaled_down(row, out_height, height);
        let bottom = scaled_down(row + 1, out_height, height);
        for column in 0..out_width {
            let left = scaled_down(column, out_width, width);
            let right = scaled_down(column + 1, out_width, width);
            let mut sum = 0.0;
            for y in top..bottom {
                let line = &image.rgb[(y * width + left) * 3..(y * width + right) * 3];
                for pixel in line.chunks_exact(3) {
                    let luminance = f64::from(pixel[0]) * weights[0]
                        + f64::from(pixel[1]) * weights[1]
                        + f64::from(pixel[2]) * weights[2];
                    // A NaN (from a damaged scale) is no gain.
                    sum += if luminance > 1.0 { luminance.min(limit) } else { 1.0 };
                }
            }
            // The plane is not larger than the picture, so no box is empty.
            let count = ((bottom - top) * (right - left)).max(1);
            gain.push((sum / count as f64) as f32);
        }
    }
    Ok(GainPlane {
        // Not larger than the sides of the image.
        width: i32::try_from(out_width).map_err(|_| GainError::Size)?,
        height: i32::try_from(out_height).map_err(|_| GainError::Size)?,
        max_stops,
        gain,
    })
}

/// The part of `look` that moves pixels: crop, turns, straighten, perspective, lens distortion and colour edges, and
/// spots. Tone, colour, masks, grain, detail, removed objects (their patches hold picture content) and the corner
/// light of the lens, of the file and of the lens database are left out.
#[must_use]
pub fn geometry_only(look: &Look) -> Look {
    Look {
        geometry: look.geometry,
        crop: look.crop,
        lens: LensRecipe {
            falloff: 0,
            falloff_mid: 0,
            defringe: 0,
            ..look.lens
        },
        // Only says which lens profile applies; the renderer makes no base from it.
        raw: look.raw,
        locals: look
            .locals
            .as_deref()
            .filter(|locals| !locals.spots.is_empty())
            .map(|locals| {
                Arc::new(Locals {
                    masks: Vec::new(),
                    spots: locals.spots.clone(),
                    removals: Vec::new(),
                })
            }),
        profile: look.profile.as_deref().map(|profile| {
            Arc::new(LensProfile {
                vignette: None,
                ..*profile
            })
        }),
        database: look
            .database
            .map(|DatabaseProfile(profile)| DatabaseProfile(profile.without_vignetting())),
        ..Look::default()
    }
}

impl GainPlane {
    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// Row by row, `width x height` values.
    pub fn gains(&self) -> &[f32] {
        &self.gain
    }

    /// The plane for a picture of `picture_width` x `picture_height`: not finer than [`scene_gain`] would make it for
    /// that size, each cell the mean gain of those it covers. One that is coarse enough stays as it is.
    #[must_use]
    pub fn fitted_to(self, picture_width: i32, picture_height: i32) -> Self {
        let side = |picture: i32, held: i32| {
            let held = usize::try_from(held).unwrap_or(0);
            let wanted = usize::try_from(picture).unwrap_or(0).div_ceil(REDUCTION);
            (held, wanted.min(held).max(1))
        };
        let (width, out_width) = side(picture_width, self.width);
        let (height, out_height) = side(picture_height, self.height);
        if (out_width, out_height) == (width, height) || width == 0 || height == 0 {
            return self;
        }
        let mut gain = Vec::with_capacity(out_width * out_height);
        for row in 0..out_height {
            let top = scaled_down(row, out_height, height);
            let bottom = scaled_down(row + 1, out_height, height);
            for column in 0..out_width {
                let left = scaled_down(column, out_width, width);
                let right = scaled_down(column + 1, out_width, width);
                let sum: f64 = (top..bottom)
                    .flat_map(|y| &self.gain[y * width + left..y * width + right])
                    .map(|&value| f64::from(value))
                    .sum();
                // The new plane is not larger, so no box is empty.
                let count = ((bottom - top) * (right - left)).max(1);
                gain.push((sum / count as f64) as f32);
            }
        }
        Self {
            // Not larger than the sides it had.
            width: i32::try_from(out_width).unwrap_or(self.width),
            height: i32::try_from(out_height).unwrap_or(self.height),
            max_stops: self.max_stops,
            gain,
        }
    }

    /// The plane as the picture of `look` shows it: its crop, turns, straighten, perspective, lens distortion and
    /// spots. Where a removed object was, whose own light is gone, the gain is that of what surrounds it.
    pub fn shaped(&self, look: &Look, cancel: &CancelToken) -> Result<Self, GainError> {
        let mut source = self.clone();
        for removal in look.removals() {
            source.fill_removed(removal);
        }
        let geometry = geometry_only(look);
        if self.max_stops <= 0.0 || (!geometry.reshapes() && geometry.spots().is_empty()) {
            return Ok(source);
        }
        // The renderer works on 8 bits: the logarithm of the gain, in green (colour edges move only red and blue).
        let mut buffer = PixelBuffer::allocate(self.width, self.height, PixelLayout::Bgr32)?;
        for (pixel, &gain) in buffer.bytes_mut()?.chunks_exact_mut(4).zip(&source.gain) {
            let code = encode(gain, self.max_stops);
            pixel.copy_from_slice(&[code, code, code, u8::MAX]);
        }
        let Some(rendered) = render_look_cancellable(&buffer, &geometry, RenderScale::FULL, cancel)? else {
            return Ok(source);
        };
        let mut gain = Vec::new();
        for y in 0..rendered.height() {
            let row = rendered.get_row(y)?;
            gain.extend(
                row.chunks_exact(4)
                    .map(|pixel| (f32::from(pixel[1]) / 255.0 * self.max_stops).exp2()),
            );
        }
        Ok(Self {
            width: rendered.width(),
            height: rendered.height(),
            max_stops: self.max_stops,
            gain,
        })
    }

    /// Gives the cells under a removed object, which are those where its patch has alpha (not its whole area), the
    /// median gain of the cells next to them. Parts that do not touch are filled each from its own surroundings.
    fn fill_removed(&mut self, removal: &Removal) {
        let Some(blob) = removal.pixels.as_deref().filter(|_| removal.on) else {
            return;
        };
        let alpha = self.patch_alpha(removal.area, blob);
        let opacity = removal.opacity.clamp(1, 100) as f32 / 100.0;
        let width = usize::try_from(self.width).unwrap_or(0).max(1);
        let length = self.gain.len();
        let neighbours = |at: usize| {
            [
                (at % width > 0).then(|| at - 1),
                (at % width + 1 < width).then(|| at + 1),
                at.checked_sub(width),
                Some(at + width).filter(|&below| below < length),
            ]
            .into_iter()
            .flatten()
        };
        let mut seen = vec![false; length];
        let (mut part, mut around) = (Vec::new(), Vec::new());
        for start in 0..length {
            if alpha[start] == 0 || seen[start] {
                continue;
            }
            seen[start] = true;
            part.clear();
            part.push(start);
            around.clear();
            let mut next = 0;
            while let Some(&at) = part.get(next) {
                next += 1;
                for neighbour in neighbours(at) {
                    if alpha[neighbour] == 0 {
                        around.push(self.gain[neighbour]);
                    } else if !seen[neighbour] {
                        seen[neighbour] = true;
                        part.push(neighbour);
                    }
                }
            }
            around.sort_by(f32::total_cmp);
            let fill = around.get(around.len() / 2).copied().unwrap_or(1.0);
            for &at in &part {
                let amount = f32::from(alpha[at]) / 255.0 * opacity;
                self.gain[at] += amount * (fill - self.gain[at]);
            }
        }
    }

    /// For each cell, the largest alpha of the patch `blob`, stretched over `area`, that touches it.
    fn patch_alpha(&self, area: (Point, Point), blob: &Blob) -> Vec<u8> {
        let mut alpha = vec![0_u8; self.gain.len()];
        let (Ok(across), Ok(down)) = (usize::try_from(blob.shape.width), usize::try_from(blob.shape.height)) else {
            return alpha;
        };
        let length = across.checked_mul(down).and_then(|pixels| pixels.checked_mul(4));
        if across == 0 || length != Some(blob.pixels.len()) {
            return alpha;
        }
        // The cells, of `count` along a side, that pixel `at` of the `size` patch pixels over `start..end` touches.
        let cells = |start: i32, end: i32, at: usize, size: usize, count: i32| {
            let (at, size, count) = (at as i64, size as i64, i64::from(count));
            let span = i64::from(end) - i64::from(start);
            // In stored units times `size * count`; a point, a patch side and a plane side keep it far inside `i64`.
            let first = (i64::from(start) * size + at * span) * count;
            let last = first + span * count;
            let cell = i64::from(LOCALS_SCALE) * size;
            first.div_euclid(cell).max(0)..(-(-last).div_euclid(cell)).min(count)
        };
        let (from, to) = area;
        for (at, pixel) in blob.pixels.chunks_exact(4).enumerate() {
            if pixel[3] == 0 {
                continue;
            }
            let columns = cells(from.x, to.x, at % across, across, self.width);
            for row in cells(from.y, to.y, at / across, down, self.height) {
                for column in columns.clone() {
                    let index = usize::try_from(row * i64::from(self.width) + column).unwrap_or(usize::MAX);
                    if let Some(most) = alpha.get_mut(index) {
                        *most = (*most).max(pixel[3]);
                    }
                }
            }
        }
        alpha
    }

    /// Sets the gain to 1 wherever `overlay` (premultiplied BGRA, a watermark) covers anything. Its top left corner is
    /// at `origin` of the final picture of `picture` (width, height), as [`crate::watermark::origin`] gives it; the
    /// plane stands for that whole picture.
    pub fn clear_under(
        &mut self,
        overlay: &PixelBuffer,
        origin: (i32, i32),
        picture: (i32, i32),
    ) -> Result<(), PixelBufferError> {
        let (width, height) = (i64::from(self.width), i64::from(self.height));
        let (full_width, full_height) = (i64::from(picture.0), i64::from(picture.1));
        if full_width <= 0 || full_height <= 0 {
            return Ok(());
        }
        // The pixels of the plane that the pixel `value` of the picture touches.
        let cells = |value: i64, size: i64, count: i64| (value * count / size)..((value + 1) * count + size - 1) / size;
        for row in 0..overlay.height() {
            let y = i64::from(origin.1) + i64::from(row);
            if y < 0 || y >= full_height {
                continue;
            }
            for (column, pixel) in overlay.get_row(row)?.chunks_exact(4).enumerate() {
                let x = i64::from(origin.0).saturating_add(i64::try_from(column).unwrap_or(i64::MAX));
                if pixel[3] == 0 || x < 0 || x >= full_width {
                    continue;
                }
                for plane_y in cells(y, full_height, height) {
                    for plane_x in cells(x, full_width, width) {
                        // Inside the plane, as `x` and `y` are inside the picture.
                        if let Some(gain) = self
                            .gain
                            .get_mut(usize::try_from(plane_y * width + plane_x).unwrap_or(usize::MAX))
                        {
                            *gain = 1.0;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The byte of `gain` on a logarithmic scale of `stops`, which is above 0.
fn encode(gain: f32, stops: f32) -> u8 {
    // The cast saturates, and 0 is what a NaN gives.
    (gain.max(1.0).log2() / stops * 255.0).round() as u8
}

/// `plane` as it is stored, scaled to its largest gain.
#[must_use]
pub fn finish(plane: &GainPlane) -> GainMap {
    let largest = plane.gain.iter().copied().fold(1.0_f32, f32::max);
    let max_log2 = largest.log2();
    let gray = if max_log2 > 0.0 {
        plane.gain.iter().map(|&gain| encode(gain, max_log2)).collect()
    } else {
        vec![0; plane.gain.len()]
    };
    GainMap {
        gray,
        width: plane.width,
        height: plane.height,
        max_log2,
    }
}
