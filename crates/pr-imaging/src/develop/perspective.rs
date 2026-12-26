//! Perspective correction (Rust-only): the homography of a turned pinhole camera and the largest picture of the photo's
//! own ratio without an empty corner. It is a part of the one resample of `geometry`; the straighten angle is inside it.
//!
//! A pixel `(x, y)` of the upright `W` x `H` photo is at `a = (x + 0.5 - W/2) / d`, `b = (y + 0.5 - H/2) / d`, with `d`
//! the half diagonal and `b` downwards. The ray `(a, b, f)`, `f` the focal length, is turned by the vertical angle `p`,
//! then by the horizontal one `q`, and projected back. The result is scaled by `cos p cos q` and the aspect, then turned by
//! the straighten angle.

use super::Geometry;

/// The focal length, in hundredths of the half diagonal, that 0 stands for.
pub(super) const DEFAULT_FOCAL: i16 = 125;

/// A corner of the photo nearer to the horizon than this, as a share of the centre, is not corrected.
pub(super) const LEAST_W: f64 = 0.1;

/// Rounding left in the solution of the frame.
const TOLERANCE: f64 = 1e-9;

type Matrix = [[f64; 3]; 3];

/// A homography between two planes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Projective(Matrix);

impl Projective {
    pub(super) fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let [u, v, w] = self.0.map(|row| row[0] * x + row[1] * y + row[2]);
        (u / w, v / w)
    }

    /// The other way; `None` for a map that cannot be undone.
    pub(super) fn inverse(&self) -> Option<Self> {
        invert(self.0).map(Self)
    }
}

/// The corrected picture of one photo.
#[derive(Debug, Clone, Copy)]
pub(super) struct Frame {
    pub(super) size: (i32, i32),
    /// From a pixel of the picture to the position in the upright photo.
    pub(super) map: Projective,
}

/// The one function that decides whether there is a perspective to correct, so that the size of the picture and the
/// positions in it agree. `None`: neutral values, an unknown size, or a corner at the horizon.
pub(super) fn frame(width: i32, height: i32, geometry: Geometry) -> Option<Frame> {
    let geometry = geometry.clamped();
    if geometry.perspective.is_neutral() || width <= 0 || height <= 0 {
        return None;
    }
    solve(width, height, geometry)
}

/// [`frame`] of any geometry, also one with nothing but an angle.
fn solve(width: i32, height: i32, geometry: Geometry) -> Option<Frame> {
    let values = geometry.perspective;
    let (w, h) = (f64::from(width), f64::from(height));
    let diagonal = w.hypot(h) / 2.0;
    let camera = camera(geometry);
    let quad = corners(&camera, w / (2.0 * diagonal), h / (2.0 * diagonal))?;
    let ratio = w / h;
    let planes = planes(quad, ratio)?;
    let (centre, largest) = largest(&planes)?;
    let half = largest / (1.0 + f64::from(values.scale) / 100.0);
    let (across, down) = placed(&planes, centre, half, (values.offset_x, values.offset_y));
    let side = |length: f64, most: f64| (length + 1e-6).floor().clamp(1.0, most) as i32;
    let size = (side(2.0 * ratio * half * diagonal, w), side(2.0 * half * diagonal, h));
    let start = |centre: f64, length: i32| centre + (0.5 - f64::from(length) / 2.0) / diagonal;
    let from_picture = [
        [1.0 / diagonal, 0.0, start(across, size.0)],
        [0.0, 1.0 / diagonal, start(down, size.1)],
        [0.0, 0.0, 1.0],
    ];
    let to_photo = [
        [diagonal, 0.0, w / 2.0 - 0.5],
        [0.0, diagonal, h / 2.0 - 0.5],
        [0.0, 0.0, 1.0],
    ];
    let map = multiply(to_photo, multiply(invert(camera)?, from_picture));
    Some(Frame {
        size,
        map: Projective(map),
    })
}

/// From `(a, b, 1)` of the photo to the corrected plane; the middle of the photo has `w = 1`.
fn camera(geometry: Geometry) -> Matrix {
    let values = geometry.perspective;
    let focal = if values.focal == 0 { DEFAULT_FOCAL } else { values.focal };
    let angle = |hundredths: i32| (f64::from(hundredths) / 100.0).to_radians();
    turned_camera(
        (angle(values.vertical.into()), angle(values.horizontal.into())),
        angle(geometry.straighten),
        f64::from(focal) / 100.0,
        values.aspect,
    )
}

/// [`camera`] of values that are not rounded: the angles in radians, the focal length in half diagonals.
pub(super) fn turned_camera((vertical, horizontal): (f64, f64), straighten: f64, focal: f64, aspect: i8) -> Matrix {
    let (sin_p, cos_p) = vertical.sin_cos();
    let (sin_q, cos_q) = horizontal.sin_cos();
    let (sin_t, cos_t) = straighten.sin_cos();
    let stretch = (f64::from(aspect) / 200.0).exp2();
    let (kx, ky) = (focal * cos_p * cos_q * stretch, focal * cos_p * cos_q / stretch);
    let across = [cos_q * kx, -sin_q * sin_p * kx, -sin_q * cos_p * focal * kx];
    let down = [0.0, cos_p * ky, -sin_p * focal * ky];
    let depth = [sin_q, cos_q * sin_p, cos_q * cos_p * focal];
    // Positive: a focal length of at least 1 and two angles below a right angle.
    let middle = depth[2];
    [
        std::array::from_fn(|i| (cos_t * across[i] - sin_t * down[i]) / middle),
        std::array::from_fn(|i| (sin_t * across[i] + cos_t * down[i]) / middle),
        depth.map(|value| value / middle),
    ]
}

/// The images of the corners `(±a, ±b)`, clockwise on the screen from the top left.
fn corners(camera: &Matrix, a: f64, b: f64) -> Option<[(f64, f64); 4]> {
    let mut images = [(0.0, 0.0); 4];
    for (image, (x, y)) in images.iter_mut().zip([(-a, -b), (a, -b), (a, b), (-a, b)]) {
        let [s, r, w] = camera.map(|row| row[0] * x + row[1] * y + row[2]);
        if w < LEAST_W {
            return None;
        }
        *image = (s / w, r / w);
    }
    Some(images)
}

/// One side of the picture as `normal . centre + half * reach <= limit` for a rectangle of the photo's ratio.
#[derive(Debug, Clone, Copy, Default)]
struct Plane {
    normal: [f64; 2],
    reach: f64,
    limit: f64,
}

fn planes(quad: [(f64, f64); 4], ratio: f64) -> Option<[Plane; 4]> {
    let mut planes = [Plane::default(); 4];
    let next = quad.iter().cycle().skip(1);
    for (plane, (&(x, y), &(to_x, to_y))) in planes.iter_mut().zip(quad.iter().zip(next)) {
        let length = (to_x - x).hypot(to_y - y);
        if length <= 0.0 {
            return None;
        }
        // Outwards, as the corners go clockwise on the screen.
        let normal = [(to_y - y) / length, -(to_x - x) / length];
        *plane = Plane {
            normal,
            reach: normal[0].abs() * ratio + normal[1].abs(),
            limit: normal[0] * x + normal[1] * y,
        };
    }
    Some(planes)
}

/// The largest half height of a rectangle inside the four sides and its centre: the mean of the centres that reach it.
fn largest(planes: &[Plane; 4]) -> Option<((f64, f64), f64)> {
    let feasible = |(x, y, half): (f64, f64, f64)| {
        planes
            .iter()
            .all(|p| p.normal[0] * x + p.normal[1] * y + half * p.reach <= p.limit + TOLERANCE)
    };
    // The largest lies where three sides are tight.
    let found: [Option<(f64, f64, f64)>; 4] = std::array::from_fn(|skip| -> Option<(f64, f64, f64)> {
        let row = |index: usize| {
            let plane = planes[(skip + 1 + index) % 4];
            ([plane.normal[0], plane.normal[1], plane.reach], plane.limit)
        };
        let (rows, limits): (Vec<_>, Vec<_>) = (0..3).map(row).unzip();
        let inverse = invert([rows[0], rows[1], rows[2]])?;
        let [x, y, half] = inverse.map(|row| row[0] * limits[0] + row[1] * limits[1] + row[2] * limits[2]);
        Some((x, y, half)).filter(|&solution| half > 0.0 && feasible(solution))
    });
    let half = found.iter().flatten().map(|&(_, _, half)| half).reduce(f64::max)?;
    let (mut x, mut y, mut count) = (0.0, 0.0, 0.0);
    for &(at_x, at_y, _) in found.iter().flatten().filter(|found| found.2 >= half - TOLERANCE) {
        x += at_x;
        y += at_y;
        count += 1.0;
    }
    Some(((x / count, y / count), half))
}

/// The centre of a rectangle of half height `half`, moved by `offset` percent of its free space: first across, then down.
fn placed(planes: &[Plane; 4], (x, y): (f64, f64), half: f64, offset: (i8, i8)) -> (f64, f64) {
    let moved = |from: f64, axis: usize, other: f64, offset: i8| {
        if offset == 0 {
            return from;
        }
        let (mut low, mut high) = (f64::NEG_INFINITY, f64::INFINITY);
        for plane in planes {
            let along = plane.normal[axis];
            let rest = plane.limit - plane.normal[1 - axis] * other - half * plane.reach;
            if along > TOLERANCE {
                high = high.min(rest / along);
            } else if along < -TOLERANCE {
                low = low.max(rest / along);
            }
        }
        let free = if offset > 0 { high - from } else { from - low };
        if free.is_finite() {
            from + f64::from(offset) / 100.0 * free.max(0.0)
        } else {
            from
        }
    };
    let across = moved(x, 0, y, offset.0);
    (across, moved(y, 1, across, offset.1))
}

fn multiply(a: Matrix, b: Matrix) -> Matrix {
    a.map(|row| std::array::from_fn(|column| row[0] * b[0][column] + row[1] * b[1][column] + row[2] * b[2][column]))
}

/// By the adjugate; `None` without a determinant.
fn invert(m: Matrix) -> Option<Matrix> {
    let cofactor = |row: usize, column: usize| {
        let at = |r: usize, c: usize| m[(row + r) % 3][(column + c) % 3];
        at(1, 1) * at(2, 2) - at(1, 2) * at(2, 1)
    };
    let determinant = m[0][0] * cofactor(0, 0) + m[0][1] * cofactor(0, 1) + m[0][2] * cofactor(0, 2);
    if determinant.abs() < 1e-12 {
        return None;
    }
    Some(std::array::from_fn(|row| {
        std::array::from_fn(|column| cofactor(column, row) / determinant)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::develop::geometry::{Positions, straightened_size};
    use crate::develop::{CropRect, Perspective};

    #[test]
    fn with_an_angle_alone_the_frame_and_its_positions_are_those_of_straighten() {
        for (width, height) in [(600, 400), (400, 600), (500, 500), (4000, 3000)] {
            for straighten in [-1500, -250, 1, 333, 1500] {
                let geometry = Geometry {
                    straighten,
                    ..Geometry::default()
                };
                let frame = solve(width, height, geometry).expect("frame");
                assert_eq!(
                    frame.size,
                    straightened_size(width, height, straighten),
                    "{width}x{height} {straighten}"
                );
                let rect = CropRect {
                    x: 0,
                    y: 0,
                    width: frame.size.0,
                    height: frame.size.1,
                };
                let positions = Positions::of(width, height, rect, geometry);
                for (i, j) in [(0, 0), (rect.width - 1, 0), (7, 11), (rect.width - 1, rect.height - 1)] {
                    let (i, j) = (f64::from(i), f64::from(j));
                    let (x, y) = frame.map.apply(i, j);
                    let (expected_x, expected_y) = positions.source(i, j);
                    assert!(
                        (x - expected_x).abs() < 1e-5 && (y - expected_y).abs() < 1e-5,
                        "{width}x{height} {straighten} ({i}, {j}): ({x}, {y}) for ({expected_x}, {expected_y})"
                    );
                }
            }
        }
    }

    fn extremes() -> Vec<Geometry> {
        let mut all = Vec::new();
        for vertical in [-2500, 0, 2500] {
            for horizontal in [-2500, 0, 2500] {
                for straighten in [-1500, 0, 1500] {
                    for (aspect, scale, offset) in [(0, 0, 0), (100, 0, 100), (-100, 100, -100)] {
                        all.push(Geometry {
                            turns: 0,
                            straighten,
                            perspective: Perspective {
                                vertical,
                                horizontal,
                                focal: 100,
                                aspect,
                                scale,
                                offset_x: offset,
                                offset_y: -offset,
                            },
                        });
                    }
                }
            }
        }
        all
    }

    #[test]
    fn no_pixel_of_the_border_maps_outside_the_photo() {
        for (width, height) in [(600, 400), (400, 600), (500, 500), (1, 1)] {
            for geometry in extremes() {
                let Some(frame) = frame(width, height, geometry) else {
                    assert!(geometry.clamped().perspective.is_neutral(), "{geometry:?}");
                    continue;
                };
                let (across, down) = frame.size;
                assert!(
                    (1..=width).contains(&across) && (1..=height).contains(&down),
                    "{geometry:?}: {across}x{down}"
                );
                let top_and_bottom = (0..across).flat_map(|i| [(i, 0), (i, down - 1)]);
                let sides = (0..down).flat_map(|j| [(0, j), (across - 1, j)]);
                for (i, j) in top_and_bottom.chain(sides) {
                    let (x, y) = frame.map.apply(f64::from(i), f64::from(j));
                    let inside = |at: f64, length: i32| (-0.5 - 1e-6..=f64::from(length) - 0.5 + 1e-6).contains(&at);
                    assert!(
                        inside(x, width) && inside(y, height),
                        "{width}x{height} {geometry:?} ({i}, {j}): ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn a_map_and_its_inverse_give_the_point_back() {
        let geometry = extremes()
            .into_iter()
            .find(|geometry| !geometry.perspective.is_neutral())
            .expect("values");
        let map = frame(600, 400, geometry).expect("frame").map;
        let back = map.inverse().expect("inverse");
        for (x, y) in [(0.0, 0.0), (17.5, 230.25), (250.0, 100.0)] {
            let (from_x, from_y) = map.apply(x, y);
            let (to_x, to_y) = back.apply(from_x, from_y);
            assert!(
                (to_x - x).abs() < 1e-6 && (to_y - y).abs() < 1e-6,
                "({x}, {y}): ({to_x}, {to_y})"
            );
        }
    }
}
