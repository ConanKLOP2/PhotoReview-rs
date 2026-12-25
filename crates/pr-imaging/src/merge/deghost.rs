//! Rust-only, no C# counterpart: finds what moved between the photos of a blend, so that [`super::fusion`] can leave
//! those parts of a frame out.
//!
//! The work is done on the mean colour at a quarter of each side, channel by channel, so that one channel clipping in a
//! saturated colour is not read as movement. The reference values are carried to the exposure of another frame by a
//! table per channel, made twice: first from the median the frame has where the reference has each value (made never to
//! fall), which a large moving thing does not drag along; then by matching the cumulative histograms of the measurable
//! blocks the first table did not mark, which also finds what only the reference shows in a tone of its own. A block is
//! moving when a channel of the other frame is more than 25 levels outside what the reference has in the 3x3 blocks
//! around it, so an edge that is a pixel off does not count. The marks are then grown by two blocks. Not found:
//! movement inside areas clipped in the reference, and something only the reference shows when it is narrower than
//! about three blocks or when the table carries its value close to what is behind it. A moving thing that covers most
//! of the picture can leave the still rest marked.

use super::filled;
use super::fusion::FuseError;

/// Pixels per side of one block of the analysis.
pub const QUARTER: usize = 4;
/// A channel of the reference below or above these says nothing about the scene.
const MEASURABLE: std::ops::RangeInclusive<u8> = 6..=249;
/// The largest difference that is not movement.
const THRESHOLD: u8 = 25;
/// Blocks by which the marks are grown to each side.
const GROW: usize = 2;

/// The mean colour, in Bgr order, of every block of [`QUARTER`] x [`QUARTER`] pixels of `bgr`, whole rows of `width`
/// Bgr32 pixels, into `out`, `width.div_ceil(QUARTER)` blocks per row of blocks. Blocks at the right and bottom edge are
/// averaged over the pixels they have.
pub fn block_means(bgr: &[u8], width: usize, out: &mut [[u8; 3]]) {
    if width == 0 {
        return;
    }
    let row = width * 4;
    let blocks = out.chunks_mut(width.div_ceil(QUARTER));
    for (rows, line) in bgr.chunks(row * QUARTER).zip(blocks) {
        for (block, value) in line.iter_mut().enumerate() {
            let columns = block * QUARTER..((block + 1) * QUARTER).min(width);
            let (mut sums, mut count) = ([0_u32; 3], 0_u32);
            for pixels in rows.chunks_exact(row) {
                for pixel in pixels[columns.start * 4..columns.end * 4].chunks_exact(4) {
                    for (sum, &channel) in sums.iter_mut().zip(pixel) {
                        *sum += u32::from(channel);
                    }
                    count += 1;
                }
            }
            // A rounded mean of bytes is a byte.
            *value = sums.map(|sum| ((sum + count / 2) / count.max(1)) as u8);
        }
    }
}

/// Which blocks of `frame` moved against `reference`: two planes of the same size, as [`block_means`] makes them,
/// `width` blocks per row.
///
/// # Errors
/// [`FuseError::OutOfMemory`].
pub fn moving(reference: &[[u8; 3]], frame: &[[u8; 3]], width: usize) -> Result<Vec<bool>, FuseError> {
    let len = reference.len().min(frame.len());
    let mut marks = filled(len, false).map_err(|_| FuseError::OutOfMemory)?;
    if width == 0 || len < width {
        return Ok(marks);
    }
    let (reference, frame) = (&reference[..len], &frame[..len]);
    let mut first = filled(len, false).map_err(|_| FuseError::OutOfMemory)?;
    // How often a value of the reference and one of the frame are at the same place.
    let mut joint = filled(256 * 256, 0_u32).map_err(|_| FuseError::OutOfMemory)?;
    for channel in 0..3 {
        joint.fill(0);
        for (from, to) in reference.iter().zip(frame) {
            joint[usize::from(from[channel]) * 256 + usize::from(to[channel])] += 1;
        }
        judge(reference, frame, width, channel, &fitted(&joint), &mut first);
    }
    for channel in 0..3 {
        let still = reference.iter().zip(frame).zip(&first).filter(|&(_, &mark)| !mark);
        // Clipped values of the reference are never marked above, so they could hold anything that moved.
        let pairs = still.map(|((from, to), _)| (from[channel], to[channel]));
        let table = matching(pairs.filter(|(from, _)| MEASURABLE.contains(from)));
        judge(reference, frame, width, channel, &table, &mut marks);
    }
    grow(&marks, width)
}

/// Marks the blocks whose `channel` in `frame` is out of what `table` makes of the reference around them.
fn judge(
    reference: &[[u8; 3]],
    frame: &[[u8; 3]],
    width: usize,
    channel: usize,
    table: &[u8; 256],
    marks: &mut [bool],
) {
    let height = reference.len() / width;
    for y in 0..height {
        for x in 0..width {
            let at = y * width + x;
            if !MEASURABLE.contains(&reference[at][channel]) {
                continue;
            }
            let (mut low, mut high) = (u8::MAX, u8::MIN);
            for row in y.saturating_sub(1)..(y + 2).min(height) {
                for block in &reference[row * width..][x.saturating_sub(1)..(x + 2).min(width)] {
                    low = low.min(block[channel]);
                    high = high.max(block[channel]);
                }
            }
            // The table never falls, so the ends of the range stay its ends.
            let low = table[usize::from(low)].saturating_sub(THRESHOLD);
            let high = table[usize::from(high)].saturating_add(THRESHOLD);
            marks[at] |= frame[at][channel] < low || frame[at][channel] > high;
        }
    }
}

/// For every value of the reference in `joint` (256 counts of frame values for each) the median of the frame there,
/// made never to fall: neighbouring values that would are given the median of all their pixels.
fn fitted(joint: &[u32]) -> [u8; 256] {
    // The first value and the median of every run of values that share one.
    let mut runs = [(0_usize, 0_u8); 256];
    let mut len = 0;
    for (value, row) in joint.chunks_exact(256).enumerate() {
        if row.iter().all(|&count| count == 0) {
            continue;
        }
        let (mut first, mut middle) = (value, median(row));
        while len > 0 && runs[len - 1].1 > middle {
            len -= 1;
            first = runs[len].0;
            middle = median(&joint[first * 256..(value + 1) * 256]);
        }
        runs[len] = (first, middle);
        len += 1;
    }
    let mut table = [0_u8; 256];
    for &(first, middle) in &runs[..len] {
        table[first..].fill(middle);
    }
    table
}

/// The median of the frame values counted in `rows`, 256 counts each.
fn median(rows: &[u32]) -> u8 {
    let mut counts = [0_u64; 256];
    for row in rows.chunks_exact(256) {
        for (total, &count) in counts.iter_mut().zip(row) {
            *total += u64::from(count);
        }
    }
    let all: u64 = counts.iter().sum();
    let mut reached = 0;
    for (value, &count) in (0..=u8::MAX).zip(&counts) {
        reached += count;
        if 2 * reached >= all {
            return value;
        }
    }
    u8::MAX
}

/// For every value of the reference the value of the frame at the same place in the cumulative histogram of `pairs` of
/// the two.
fn matching(pairs: impl Iterator<Item = (u8, u8)>) -> [u8; 256] {
    let (mut from, mut to) = ([0_u64; 256], [0_u64; 256]);
    for (reference, frame) in pairs {
        from[usize::from(reference)] += 1;
        to[usize::from(frame)] += 1;
    }
    let mut table = [0_u8; 256];
    let (mut below, mut reached, mut at) = (0_u64, to[0], 0_u8);
    for (entry, &own) in table.iter_mut().zip(&from) {
        // Twice the rank of the middle of this value's pixels, which stays a whole number; at least the first pixel, so
        // that values below all of `pairs` get the lowest of the frame.
        let middle = (2 * below + own).max(1);
        while 2 * reached < middle && at < u8::MAX {
            at += 1;
            reached += to[usize::from(at)];
        }
        *entry = at;
        below += own;
    }
    table
}

/// `marks` grown by [`GROW`] to each side, along the rows and then along the columns.
fn grow(marks: &[bool], width: usize) -> Result<Vec<bool>, FuseError> {
    let mut across = filled(marks.len(), false).map_err(|_| FuseError::OutOfMemory)?;
    for (out, row) in across.chunks_exact_mut(width).zip(marks.chunks_exact(width)) {
        for (x, value) in out.iter_mut().enumerate() {
            *value = row[x.saturating_sub(GROW)..(x + GROW + 1).min(width)].contains(&true);
        }
    }
    let mut grown = filled(marks.len(), false).map_err(|_| FuseError::OutOfMemory)?;
    let height = marks.len() / width;
    for (y, out) in grown.chunks_exact_mut(width).enumerate() {
        for row in y.saturating_sub(GROW)..(y + GROW + 1).min(height) {
            for (value, &mark) in out.iter_mut().zip(&across[row * width..]) {
                *value |= mark;
            }
        }
    }
    Ok(grown)
}
