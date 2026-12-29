//! Straight edge pieces of a picture, for the automatic upright (Rust-only). Written from the textbook ideas, no code
//! taken from a detector: the gradient of a lightly blurred luma plane, thinned to its ridge across the edge (with a
//! parabola for the part of a pixel), grown into connected pixels of about the same gradient direction, and each group
//! fitted by the principal axis of its points. Groups that are short, curved or full of holes are left out. The same
//! picture gives the same segments.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer};

use super::render::LookError;

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// The smallest gradient, in grey levels per pixel, that starts a segment, and that one grows through.
const SEED_GRADIENT: f32 = 4.0;
const GROW_GRADIENT: f32 = 2.0;
/// The cosine of the most a pixel's gradient may be off the mean one of its segment: 22.5 degrees.
const SAME_DIRECTION: f32 = 0.924;
/// The shortest segment, as a share of the long side.
const SHORTEST: f64 = 0.06;
/// The most the points of a segment may spread across it (root of the mean square): in pixels, and as a share of its
/// length, which keeps out the chords of a small curve.
const WIDEST: f64 = 1.0;
const WIDEST_SHARE: f64 = 0.012;
/// The fewest points per pixel of length.
const DENSEST_HOLE: f64 = 0.6;
/// The longest segments kept.
const MOST_SEGMENTS: usize = 300;
/// Rows between two looks at the cancel token.
const ROWS_PER_CHECK: usize = 64;

/// A straight piece of an edge, by its ends in pixels of the picture it was found in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Segment {
    pub(super) from: (f64, f64),
    pub(super) to: (f64, f64),
}

impl Segment {
    pub(super) fn length(&self) -> f64 {
        (self.to.0 - self.from.0).hypot(self.to.1 - self.from.1)
    }
}

/// A pixel on the ridge of an edge: its place to a part of a pixel and the unit vector of its gradient.
#[derive(Debug, Clone, Copy)]
struct Ridge {
    x: f32,
    y: f32,
    across: (f32, f32),
    strength: f32,
}

fn check(cancel: &CancelToken) -> Result<(), LookError> {
    if cancel.is_canceled() {
        Err(LookError::Canceled)
    } else {
        Ok(())
    }
}

/// The segments of `picture`, longest first.
pub(super) fn segments(picture: &PixelBuffer, cancel: &CancelToken) -> Result<Vec<Segment>, LookError> {
    let width = usize::try_from(picture.width()).unwrap_or(0);
    let height = usize::try_from(picture.height()).unwrap_or(0);
    if width < 8 || height < 8 {
        return Ok(Vec::new());
    }
    let luma = blurred(&luma(picture, width, height)?, width, height);
    check(cancel)?;
    let ridges = ridges(&luma, width, height, cancel)?;
    let shortest = SHORTEST * width.max(height) as f64;
    let mut found = grow(&ridges, width, height, shortest, cancel)?;
    found.sort_by(|a, b| b.length().total_cmp(&a.length()));
    found.truncate(MOST_SEGMENTS);
    Ok(found)
}

fn luma(picture: &PixelBuffer, width: usize, height: usize) -> Result<Vec<f32>, LookError> {
    let bytes = picture.bytes()?;
    let stride = usize::try_from(picture.stride()).unwrap_or(0);
    let mut luma = vec![0.0; width * height];
    for (line, out) in bytes.chunks(stride.max(1)).zip(luma.chunks_exact_mut(width)) {
        for (pixel, value) in line.chunks_exact(PIXEL).zip(out) {
            // Blue, green, red.
            *value = 0.114 * f32::from(pixel[0]) + 0.587 * f32::from(pixel[1]) + 0.299 * f32::from(pixel[2]);
        }
    }
    Ok(luma)
}

/// With the weights 1, 2, 1 across and down; the border repeats.
fn blurred(source: &[f32], width: usize, height: usize) -> Vec<f32> {
    let mut across = vec![0.0; source.len()];
    for (line, out) in source.chunks_exact(width).zip(across.chunks_exact_mut(width)) {
        for (x, value) in out.iter_mut().enumerate() {
            *value = (line[x.saturating_sub(1)] + 2.0 * line[x] + line[(x + 1).min(width - 1)]) / 4.0;
        }
    }
    let mut down = vec![0.0; source.len()];
    for (index, value) in down.iter_mut().enumerate() {
        let above = if index >= width { index - width } else { index };
        let below = if index / width + 1 < height {
            index + width
        } else {
            index
        };
        *value = (across[above] + 2.0 * across[index] + across[below]) / 4.0;
    }
    down
}

/// The pixels whose gradient is largest of the three across their edge.
fn ridges(luma: &[f32], width: usize, height: usize, cancel: &CancelToken) -> Result<Vec<Option<Ridge>>, LookError> {
    let mut gradient = vec![(0.0_f32, 0.0_f32, 0.0_f32); luma.len()];
    for y in 1..height - 1 {
        if y % ROWS_PER_CHECK == 0 {
            check(cancel)?;
        }
        for x in 1..width - 1 {
            let at = |dx: usize, dy: usize| luma[(y + dy - 1) * width + x + dx - 1];
            let gx = (at(2, 0) + 2.0 * at(2, 1) + at(2, 2) - at(0, 0) - 2.0 * at(0, 1) - at(0, 2)) / 8.0;
            let gy = (at(0, 2) + 2.0 * at(1, 2) + at(2, 2) - at(0, 0) - 2.0 * at(1, 0) - at(2, 0)) / 8.0;
            gradient[y * width + x] = (gx, gy, gx.hypot(gy));
        }
    }
    check(cancel)?;
    let mut ridges = vec![None; luma.len()];
    let stride = isize::try_from(width).unwrap_or(0);
    for y in 2..height - 2 {
        if y % ROWS_PER_CHECK == 0 {
            check(cancel)?;
        }
        for x in 2..width - 2 {
            let index = y * width + x;
            let (gx, gy, strength) = gradient[index];
            if strength < GROW_GRADIENT {
                continue;
            }
            // The nearest of the eight neighbours along the gradient.
            let (ax, ay) = (gx.abs(), gy.abs());
            let step: (isize, isize) = if ay <= 0.414 * ax {
                (1, 0)
            } else if ax <= 0.414 * ay {
                (0, 1)
            } else if (gx > 0.0) == (gy > 0.0) {
                (1, 1)
            } else {
                (-1, 1)
            };
            let offset = step.1 * stride + step.0;
            let before = gradient[index.wrapping_add_signed(-offset)].2;
            let after = gradient[index.wrapping_add_signed(offset)].2;
            // One side strict, so that a flat ridge of two pixels gives one.
            if strength < before || strength <= after {
                continue;
            }
            let bend = before - 2.0 * strength + after;
            let part = if bend < 0.0 {
                (0.5 * (before - after) / bend).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            ridges[index] = Some(Ridge {
                x: x as f32 + part * step.0 as f32,
                y: y as f32 + part * step.1 as f32,
                across: (gx / strength, gy / strength),
                strength,
            });
        }
    }
    Ok(ridges)
}

/// Connected ridge pixels of about one direction, from the strongest first, as segments.
fn grow(
    ridges: &[Option<Ridge>],
    width: usize,
    height: usize,
    shortest: f64,
    cancel: &CancelToken,
) -> Result<Vec<Segment>, LookError> {
    let mut seeds: Vec<(f32, usize)> = ridges
        .iter()
        .enumerate()
        .filter_map(|(index, ridge)| {
            ridge
                .filter(|r| r.strength >= SEED_GRADIENT)
                .map(|r| (r.strength, index))
        })
        .collect();
    seeds.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut used = vec![false; ridges.len()];
    let mut members: Vec<usize> = Vec::new();
    let mut found = Vec::new();
    for (count, &(_, seed)) in seeds.iter().enumerate() {
        if count % 1024 == 0 {
            check(cancel)?;
        }
        if used[seed] {
            continue;
        }
        used[seed] = true;
        members.clear();
        members.push(seed);
        let mut sum = ridges[seed].map_or((0.0, 0.0), |r| r.across);
        let mut next = 0;
        while let Some(&index) = members.get(next) {
            next += 1;
            let (x, y) = (index % width, index / width);
            for ny in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let near = ny * width + nx;
                    let Some(ridge) = ridges[near] else {
                        continue;
                    };
                    let length = sum.0.hypot(sum.1);
                    let same = ridge.across.0 * sum.0 + ridge.across.1 * sum.1 >= SAME_DIRECTION * length;
                    if !used[near] && same {
                        used[near] = true;
                        sum = (sum.0 + ridge.across.0, sum.1 + ridge.across.1);
                        members.push(near);
                    }
                }
            }
        }
        // A group of fewer points than this cannot be long and dense enough.
        if (members.len() as f64) < DENSEST_HOLE * shortest {
            continue;
        }
        let points = members.iter().filter_map(|&index| ridges[index]);
        found.extend(fit(points, shortest));
    }
    Ok(found)
}

/// The piece of the principal axis of the points that they cover; `None` for a group that is no long straight edge.
fn fit(points: impl Iterator<Item = Ridge> + Clone, shortest: f64) -> Option<Segment> {
    let (mut total, mut mx, mut my, mut count) = (0.0_f64, 0.0_f64, 0.0_f64, 0_u32);
    for point in points.clone() {
        let weight = f64::from(point.strength);
        total += weight;
        mx += weight * f64::from(point.x);
        my += weight * f64::from(point.y);
        count += 1;
    }
    if total <= 0.0 {
        return None;
    }
    let (mx, my) = (mx / total, my / total);
    let (mut xx, mut xy, mut yy) = (0.0_f64, 0.0_f64, 0.0_f64);
    for point in points.clone() {
        let (dx, dy) = (f64::from(point.x) - mx, f64::from(point.y) - my);
        let weight = f64::from(point.strength) / total;
        xx += weight * dx * dx;
        xy += weight * dx * dy;
        yy += weight * dy * dy;
    }
    let angle = 0.5 * (2.0 * xy).atan2(xx - yy);
    let (dy, dx) = angle.sin_cos();
    let narrow = (xx + yy) / 2.0 - ((xx - yy) / 2.0).hypot(xy);
    let spread = narrow.max(0.0).sqrt();
    if spread > WIDEST {
        return None;
    }
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for point in points {
        let along = (f64::from(point.x) - mx) * dx + (f64::from(point.y) - my) * dy;
        low = low.min(along);
        high = high.max(along);
    }
    let length = high - low;
    if length < shortest || spread > WIDEST_SHARE * length || f64::from(count) < DENSEST_HOLE * length {
        return None;
    }
    Some(Segment {
        from: (mx + low * dx, my + low * dy),
        to: (mx + high * dx, my + high * dy),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixels::PixelLayout;

    /// Grey `value(x, y)` pixels.
    fn picture(width: i32, height: i32, value: impl Fn(f64, f64) -> u8) -> PixelBuffer {
        let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("buffer");
        let stride = usize::try_from(buffer.stride()).expect("stride");
        for (y, line) in buffer.bytes_mut().expect("bytes").chunks_mut(stride).enumerate() {
            for (x, pixel) in line.chunks_exact_mut(PIXEL).enumerate() {
                let grey = value(x as f64, y as f64);
                pixel.copy_from_slice(&[grey, grey, grey, 255]);
            }
        }
        buffer
    }

    /// The degrees a segment leans from the axis along x.
    fn degrees(segment: &Segment) -> f64 {
        let (dx, dy) = (segment.to.0 - segment.from.0, segment.to.1 - segment.from.1);
        let turn = if dx < 0.0 { -1.0 } else { 1.0 };
        (dy * turn).atan2(dx * turn).to_degrees()
    }

    fn found(picture: &PixelBuffer) -> Vec<Segment> {
        segments(picture, &CancelToken::new()).expect("segments")
    }

    #[test]
    fn a_tilted_edge_is_one_segment_of_its_angle() {
        for tilt in [-7.0_f64, -1.0, 0.5, 4.0, 33.0] {
            let slope = tilt.to_radians().tan();
            let edge = picture(400, 300, |x, y| {
                let under = (y - 150.0 - slope * (x - 200.0)).clamp(-0.5, 0.5) + 0.5;
                (40.0 + 180.0 * under) as u8
            });
            let found = found(&edge);
            assert_eq!(found.len(), 1, "{tilt}: {found:?}");
            assert!(
                (degrees(&found[0]) - tilt).abs() < 0.2,
                "{tilt}: {}",
                degrees(&found[0])
            );
            assert!(found[0].length() > 300.0, "{tilt}: {}", found[0].length());
        }
    }

    #[test]
    fn a_flat_picture_noise_and_a_circle_give_nothing() {
        assert!(found(&picture(400, 300, |_, _| 90)).is_empty());
        let noise = picture(400, 300, |x, y| {
            let hash = (x as u32).wrapping_mul(2_654_435_761) ^ (y as u32).wrapping_mul(40_503);
            (hash.wrapping_mul(1_103_515_245) >> 24) as u8
        });
        assert!(found(&noise).is_empty(), "{:?}", found(&noise));
        let circle = picture(
            400,
            300,
            |x, y| if (x - 200.0).hypot(y - 150.0) < 60.0 { 30 } else { 220 },
        );
        assert!(found(&circle).is_empty(), "{:?}", found(&circle));
    }

    #[test]
    fn cancel_stops_the_search() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let flat = picture(64, 64, |_, _| 0);
        assert!(matches!(segments(&flat, &cancel), Err(LookError::Canceled)));
    }
}
