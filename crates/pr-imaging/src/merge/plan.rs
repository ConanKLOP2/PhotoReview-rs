//! Rust-only, no C# counterpart: how large a blended picture may be so that making it fits in memory.
//!
//! Pure arithmetic. The caller must trim the preview cache before [`plan_scale`] reads the memory source: a folder
//! that browsing has loaded into RAM would otherwise leave no budget. RAM the cache holds is not counted here.

use std::fmt;

use crate::memory_headroom::MemoryInfoSource;

const MIB: u64 = 1024 * 1024;

/// The most a merge may use.
pub const MAX_BUDGET_BYTES: u64 = 512 * MIB;
/// Left free for the rest of the system.
pub const RESERVE_BYTES: u64 = 1024 * MIB;
/// The budget when the memory of the machine cannot be read.
pub const UNKNOWN_MEMORY_BUDGET_BYTES: u64 = 256 * MIB;
/// A smaller budget refuses the merge.
pub const MIN_BUDGET_BYTES: u64 = 128 * MIB;
/// Rows of one fusion strip with both margins (512 + 2 x 64).
pub const STRIP_ROWS: u32 = 640;
/// Working buffers of the fusion, per pixel of a strip.
pub const FUSION_STRIP_BYTES_PER_PIXEL: u64 = 31;
/// A decoded, warped or output pixel.
pub const PIXEL_BYTES: u64 = 4;
/// A reduced picture with a shorter long edge is refused instead of written. A smaller original stays mergeable.
pub const MIN_OUTPUT_LONG_EDGE: u32 = 1600;
/// Upper bound of the encoded JPEG, per output pixel.
pub const JPEG_BYTES_PER_PIXEL: u64 = 2;
/// Copies of the JPEG alive at once at most: the encoder's, the one with EXIF, the one read back.
pub const JPEG_COPIES: u64 = 3;

/// The largest size of the written picture that the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputSize {
    Megapixels16,
    #[default]
    Megapixels40,
}

impl OutputSize {
    /// The most pixels the output may have.
    pub fn max_pixels(self) -> u64 {
        match self {
            Self::Megapixels16 => 16_000_000,
            Self::Megapixels40 => 40_000_000,
        }
    }
}

/// What one photo costs apart from its planned pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MergeSource {
    /// Bytes of the file that stay in RAM during the whole merge.
    pub held_bytes: u64,
    /// Peak of a decode that ignores the wanted size (a full RAW decode), its full-size bitmap included; 0 for a
    /// decoder that gives the planned size.
    pub full_decode_bytes: u64,
}

/// The estimated peak of each phase of a merge. The phases do not overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeMemory {
    /// The decoded frames, plus the largest full decode (one runs at a time).
    pub decode: u64,
    /// The decoded frames, the output, the fusion buffers of one strip, one warped strip (the fusion warps one frame at
    /// a time) and the blended low levels of the whole picture.
    pub fusion: u64,
    /// The output and the copies of the JPEG (encode, EXIF insertion, read-back).
    pub encode: u64,
}

impl MergeMemory {
    /// The estimate for frames planned at `width` x `height`. Saturates, never wraps.
    pub fn estimate(width: u32, height: u32, sources: &[MergeSource]) -> Self {
        let frame = u128::from(width) * u128::from(height) * u128::from(PIXEL_BYTES);
        let strip = u128::from(width) * u128::from(height.min(STRIP_ROWS));
        let count = sources.len() as u128;
        let held: u128 = sources.iter().map(|s| u128::from(s.held_bytes)).sum();
        let full = sources.iter().map(|s| s.full_decode_bytes).max().unwrap_or(0);
        let jpeg = u128::from(width) * u128::from(height) * u128::from(JPEG_BYTES_PER_PIXEL) * u128::from(JPEG_COPIES);
        let strip_bytes = strip.saturating_mul(u128::from(FUSION_STRIP_BYTES_PER_PIXEL + PIXEL_BYTES));
        // Three f32 planes at an eighth of each side. What the fusion keeps per frame at that size is freed before the
        // output is allocated, and is smaller than the output below 16 photos.
        let low = u128::from(width) * u128::from(height) * 3 / 16;
        let saturate = |bytes: u128| u64::try_from(bytes).unwrap_or(u64::MAX);
        Self {
            decode: saturate(
                frame
                    .saturating_mul(count)
                    .saturating_add(u128::from(full))
                    .saturating_add(held),
            ),
            fusion: saturate(
                frame
                    .saturating_mul(count.saturating_add(1))
                    .saturating_add(strip_bytes)
                    .saturating_add(low)
                    .saturating_add(held),
            ),
            encode: saturate(frame.saturating_add(jpeg).saturating_add(held)),
        }
    }

    /// The most that is in use at any time.
    pub fn peak(self) -> u64 {
        self.decode.max(self.fusion).max(self.encode)
    }
}

/// The photos of one merge.
#[derive(Debug, Clone, Copy)]
pub struct MergeRequest<'a> {
    /// Upright original size, the same for every photo.
    pub width: u32,
    pub height: u32,
    pub sources: &'a [MergeSource],
    pub output: OutputSize,
}

/// The size at which to decode, blend and write.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MergePlan {
    pub width: u32,
    pub height: u32,
    /// `width` over the original width; 1 when nothing is reduced.
    pub scale: f64,
    pub memory: MergeMemory,
}

/// Why there is no plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergePlanError {
    /// Fewer than two photos.
    TooFewPhotos,
    /// A side of the photos is 0.
    EmptySize,
    /// The budget is too small, or no size of at least [`MIN_OUTPUT_LONG_EDGE`] (or the original) fits in it.
    NotEnoughMemory,
}

impl fmt::Display for MergePlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooFewPhotos => "Merging needs at least two photos.",
            Self::EmptySize => "The photos have no size.",
            Self::NotEnoughMemory => "Not enough free memory to merge these photos.",
        })
    }
}

impl std::error::Error for MergePlanError {}

/// The bytes a merge may use now: what is free minus [`RESERVE_BYTES`], at most [`MAX_BUDGET_BYTES`];
/// [`UNKNOWN_MEMORY_BUDGET_BYTES`] when the memory is unknown. `None` below [`MIN_BUDGET_BYTES`].
pub fn merge_budget(source: &dyn MemoryInfoSource) -> Option<u64> {
    let Some(available) = source.read().available_bytes() else {
        return Some(UNKNOWN_MEMORY_BUDGET_BYTES);
    };
    let budget = u64::try_from(available)
        .unwrap_or(0)
        .saturating_sub(RESERVE_BYTES)
        .min(MAX_BUDGET_BYTES);
    (budget >= MIN_BUDGET_BYTES).then_some(budget)
}

/// The largest size, at most the original one, whose [`MergeMemory::peak`] fits [`merge_budget`] and whose pixels fit
/// the chosen output size. See the module documentation for what the caller does first.
pub fn plan_scale(request: &MergeRequest<'_>, source: &dyn MemoryInfoSource) -> Result<MergePlan, MergePlanError> {
    let &MergeRequest {
        width,
        height,
        sources,
        output,
    } = request;
    if sources.len() < 2 {
        return Err(MergePlanError::TooFewPhotos);
    }
    if width == 0 || height == 0 {
        return Err(MergePlanError::EmptySize);
    }
    let budget = merge_budget(source).ok_or(MergePlanError::NotEnoughMemory)?;
    // Rounded to the nearest pixel; at most `height`, and (2^32 - 1)^2 plus half a width still fits a u64.
    let height_at = |w: u32| {
        let rounded = (u64::from(height) * u64::from(w) + u64::from(width / 2)) / u64::from(width);
        u32::try_from(rounded).unwrap_or(height).max(1)
    };
    let fits = |w: u32| {
        let h = height_at(w);
        u64::from(w) * u64::from(h) <= output.max_pixels() && MergeMemory::estimate(w, h, sources).peak() <= budget
    };
    // Both limits grow with the width, so a binary search finds the largest that fits; 0 stands for none.
    let (mut low, mut high) = (0, width);
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        if fits(middle) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let planned_height = height_at(low);
    // A `low` of 0 (nothing fits) is refused here too.
    if low < width && low.max(planned_height) < MIN_OUTPUT_LONG_EDGE {
        return Err(MergePlanError::NotEnoughMemory);
    }
    Ok(MergePlan {
        width: low,
        height: planned_height,
        scale: f64::from(low) / f64::from(width),
        memory: MergeMemory::estimate(low, planned_height, sources),
    })
}
