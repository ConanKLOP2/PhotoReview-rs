//! Rust-only, no C# counterpart: where two photos of a panorama are cut apart inside their overlap. The cut runs from
//! top to bottom along the cheapest path of the squared difference, so it goes around what only one photo shows, and it
//! keeps to the line of equal distance to the two borders where the photos agree.

use super::{AlignError, filled};

/// The cost of a place that only one photo covers: above any difference, so the path stays in the overlap if it can.
const OUTSIDE: u64 = 1 << 40;

/// For every row of an overlap box of `width` x `height`, the first column that is taken from the right-hand photo.
/// `difference` gives the squared difference of the two photos at a place of the box, `None` where not both cover it.
/// Neighbouring rows differ by at most one column.
///
/// The cost of a place is its difference plus its distance in columns from the middle of the overlap of its row, which
/// is the line of equal distance to the borders.
///
/// # Errors
/// [`AlignError::OutOfMemory`].
pub fn find_seam(
    width: usize,
    height: usize,
    difference: impl Fn(usize, usize) -> Option<u32>,
) -> Result<Vec<usize>, AlignError> {
    let mut seam = filled(height, 0_usize)?;
    if width == 0 || height == 0 {
        return Ok(seam);
    }
    let mut found = filled(height, None::<usize>)?;
    for (y, middle) in found.iter_mut().enumerate() {
        let covered = |x: &usize| difference(*x, y).is_some();
        let first = (0..width).find(covered);
        let last = (0..width).rev().find(covered);
        *middle = first.zip(last).map(|(first, last)| first.midpoint(last));
    }
    // A row without overlap takes the middle of the row above, leading ones that of the first row below.
    let mut previous = found.iter().copied().flatten().next().unwrap_or(width / 2);
    let mut middles = filled(height, 0_usize)?;
    for (middle, row) in middles.iter_mut().zip(found) {
        previous = row.unwrap_or(previous);
        *middle = previous;
    }

    let mut steps = filled(width.checked_mul(height).ok_or(AlignError::OutOfMemory)?, 0_i8)?;
    let mut above = filled(width, 0_u64)?;
    let mut here = filled(width, 0_u64)?;
    for (y, (&middle, step)) in middles.iter().zip(steps.chunks_exact_mut(width)).enumerate() {
        for (x, (total, step)) in here.iter_mut().zip(step).enumerate() {
            let own = difference(x, y).map_or(OUTSIDE, u64::from) + x.abs_diff(middle) as u64;
            if y == 0 {
                *total = own;
                continue;
            }
            let mut best = (above[x], 0_i8);
            if x > 0 && above[x - 1] < best.0 {
                best = (above[x - 1], -1);
            }
            if x + 1 < width && above[x + 1] < best.0 {
                best = (above[x + 1], 1);
            }
            *total = own.saturating_add(best.0);
            *step = best.1;
        }
        std::mem::swap(&mut above, &mut here);
    }

    let last_middle = middles[height - 1];
    let mut x = (0..width)
        .min_by_key(|&x| (above[x], x.abs_diff(last_middle)))
        .unwrap_or(0);
    for (y, column) in seam.iter_mut().enumerate().rev() {
        *column = x;
        x = x.saturating_add_signed(isize::from(steps[y * width + x]));
    }
    Ok(seam)
}
