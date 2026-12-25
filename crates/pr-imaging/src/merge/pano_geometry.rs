//! Rust-only, no C# counterpart: where the photos of a one-row panorama lie. The camera turns about one point, so on a
//! cylinder of radius `f` (the focal length in pixels) two photos differ by a rigid motion.
//!
//! [`arrange`] matches all pairs of photos, joins them by the maximum spanning tree of their inliers, takes the order
//! from the positions (so the shooting direction does not matter), makes the middle photo the reference and levels the
//! row of centres. [`super::gain`] matches the brightness. The same photos give the same bytes.

use std::f64::consts::FRAC_PI_2;
use std::fmt;

use super::AlignError;
use super::align::{
    Homography, MIN_REFINED, PointPair, RANSAC_SEED, REFINE_POINTS, TOLERANCE, accepts, ransac, refine_point,
};
use super::features::{FrameFeatures, analyse, match_features};
use super::gray::LumaView;
use crate::pixels::PixelBuffer;

/// Fewest photos of a panorama.
pub const MIN_PHOTOS: usize = 2;
/// Most photos of a panorama.
pub const MAX_PHOTOS: usize = 12;
/// Diagonal of a 36 x 24 mm frame, in millimetres.
const DIAGONAL_35MM: f64 = 43.27;
/// The focal lengths tried without EXIF, in long sides of the photo.
const FOCAL_RANGE: (f64, f64) = (0.5, 8.0);
/// Logarithmic steps of the coarse focal search.
const FOCAL_STEPS: u32 = 128;
/// Golden-section steps around the best coarse focal length.
const GOLDEN_STEPS: u32 = 40;
/// Residuals are clipped at this share of the long side.
const CLIP_SHARE: f64 = 0.01;
/// The photo centres are levelled only if they span at least this share of the long side from left to right.
const LEVEL_SPAN: f64 = 0.1;

/// A point of the image, from its centre, on the cylinder of radius `focal`.
pub fn to_cylinder(focal: f64, x: f64, y: f64) -> (f64, f64) {
    (focal * (x / focal).atan(), focal * y / x.hypot(focal))
}

/// The inverse of [`to_cylinder`]; `None` a quarter turn or more away from the view direction.
pub fn from_cylinder(focal: f64, x: f64, y: f64) -> Option<(f64, f64)> {
    let angle = x / focal;
    (angle.abs() < FRAC_PI_2).then(|| {
        let image_x = focal * angle.tan();
        (image_x, y * image_x.hypot(focal) / focal)
    })
}

/// The focal length in pixels of a `width x height` photo from its 35 mm equivalent; `None` for 0 (unknown).
pub fn focal_from_35mm(focal_35mm: u16, width: usize, height: usize) -> Option<f64> {
    let diagonal = (width as f64).hypot(height as f64);
    (focal_35mm > 0 && diagonal > 0.0).then(|| f64::from(focal_35mm) * diagonal / DIAGONAL_35MM)
}

/// A turn about the origin followed by a shift, on the unrolled cylinder.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rigid {
    /// Radians, from the x axis towards the y axis.
    pub angle: f64,
    pub x: f64,
    pub y: f64,
}

impl Rigid {
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let (sin, cos) = self.angle.sin_cos();
        (cos * x - sin * y + self.x, sin * x + cos * y + self.y)
    }

    /// This motion followed by `next`.
    #[must_use]
    pub fn then(&self, next: &Self) -> Self {
        let (x, y) = next.apply(self.x, self.y);
        Self {
            angle: self.angle + next.angle,
            x,
            y,
        }
    }

    #[must_use]
    pub fn inverse(&self) -> Self {
        let (sin, cos) = self.angle.sin_cos();
        Self {
            angle: -self.angle,
            x: -(cos * self.x + sin * self.y),
            y: sin * self.x - cos * self.y,
        }
    }
}

/// Matched points of two photos in pixel indices: `from` in photo `first`, `to` in photo `second`.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub first: usize,
    pub second: usize,
    pub pairs: Vec<PointPair>,
}

/// One upright photo of a panorama.
#[derive(Debug, Clone, Copy)]
pub struct PanoPhoto<'a> {
    /// Shown when the photo does not fit the others.
    pub name: &'a str,
    pub pixels: &'a PixelBuffer,
    /// EXIF `FocalLengthIn35mmFilm` (see [`crate::exif_parser::try_read_focal_length_35mm`]).
    pub focal_35mm: Option<u16>,
}

/// Why there is no panorama.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanoError {
    /// Not between [`MIN_PHOTOS`] and [`MAX_PHOTOS`].
    PhotoCount(usize),
    /// A photo could not be read or analysed.
    Analysis(AlignError),
    /// The named photo does not overlap the others enough.
    Disconnected { photo: String },
    /// The pictures do not have the sizes of the layout.
    FrameMismatch,
}

impl fmt::Display for PanoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PhotoCount(count) => write!(f, "A panorama needs {MIN_PHOTOS} to {MAX_PHOTOS} photos, not {count}."),
            Self::Analysis(error) => error.fmt(f),
            Self::Disconnected { photo } => write!(f, "{photo} does not overlap the other photos enough."),
            Self::FrameMismatch => f.write_str("The photos do not match the panorama layout."),
        }
    }
}

impl std::error::Error for PanoError {}

impl From<AlignError> for PanoError {
    fn from(error: AlignError) -> Self {
        Self::Analysis(error)
    }
}

/// Where each photo lies. Canvas coordinates are pixels of the unrolled cylinder with the centre of the reference
/// photo at the origin, x to the right and y down.
#[derive(Debug, Clone, PartialEq)]
pub struct PanoLayout {
    focal: f64,
    sizes: Vec<(usize, usize)>,
    placements: Vec<Rigid>,
    order: Vec<usize>,
}

impl PanoLayout {
    /// Focal length in pixels, the radius of the cylinder.
    pub fn focal(&self) -> f64 {
        self.focal
    }

    /// Width and height of each photo, in input order.
    pub fn sizes(&self) -> &[(usize, usize)] {
        &self.sizes
    }

    /// From the cylinder of each photo (origin at its centre) to the canvas, in input order.
    pub fn placements(&self) -> &[Rigid] {
        &self.placements
    }

    /// Input indices from left to right.
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// The input index of the middle photo (the left one of two middle photos).
    pub fn reference(&self) -> usize {
        // There are at least two photos.
        self.order[(self.order.len() - 1) / 2]
    }

    /// Where the pixel index `(x, y)` of photo `photo` lies on the canvas; `None` for an unknown photo.
    pub fn to_canvas(&self, photo: usize, x: f64, y: f64) -> Option<(f64, f64)> {
        let (x, y) = centred((x, y), *self.sizes.get(photo)?);
        let (x, y) = to_cylinder(self.focal, x, y);
        Some(self.placements.get(photo)?.apply(x, y))
    }

    /// The pixel index of photo `photo` that shows the canvas point; it may lie outside the photo. `None` for an unknown
    /// photo or a point the camera cannot see.
    pub fn to_frame(&self, photo: usize, x: f64, y: f64) -> Option<(f64, f64)> {
        let size = *self.sizes.get(photo)?;
        let (x, y) = self.placements.get(photo)?.inverse().apply(x, y);
        let (x, y) = from_cylinder(self.focal, x, y)?;
        let (centre_x, centre_y) = centre(size);
        Some((x + centre_x, y + centre_y))
    }
}

fn centre((width, height): (usize, usize)) -> (f64, f64) {
    (
        width.saturating_sub(1) as f64 / 2.0,
        height.saturating_sub(1) as f64 / 2.0,
    )
}

fn centred(point: (f64, f64), size: (usize, usize)) -> (f64, f64) {
    let (centre_x, centre_y) = centre(size);
    (point.0 - centre_x, point.1 - centre_y)
}

/// A point and the place it belongs to in the other photo.
type PointPair = ((f64, f64), (f64, f64));

/// Least-squares rigid motion carrying the first point of each pair to the second; `None` for fewer than two.
fn fit_rigid(pairs: &[PointPair]) -> Option<Rigid> {
    if pairs.len() < 2 {
        return None;
    }
    let count = pairs.len() as f64;
    let sum = pairs.iter().fold([0.0_f64; 4], |sum, &(a, b)| {
        [sum[0] + a.0, sum[1] + a.1, sum[2] + b.0, sum[3] + b.1]
    });
    let [ax, ay, bx, by] = sum.map(|value| value / count);
    let (mut dot, mut cross) = (0.0_f64, 0.0_f64);
    for &(a, b) in pairs {
        let (px, py, qx, qy) = (a.0 - ax, a.1 - ay, b.0 - bx, b.1 - by);
        dot += px * qx + py * qy;
        cross += px * qy - py * qx;
    }
    let angle = cross.atan2(dot);
    let turned = Rigid { angle, x: 0.0, y: 0.0 }.apply(ax, ay);
    Some(Rigid {
        angle,
        x: bx - turned.0,
        y: by - turned.1,
    })
}

/// The rigid motion from the cylinder of `link.first` to that of `link.second`, and the sum of its squared residuals in
/// pixels of the second photo, each clipped at `clip`. Image pixels, because cylinder distances shrink with `focal` and
/// would favour a short one.
fn fit_link(focal: f64, sizes: &[(usize, usize)], link: &Link, clip: f64) -> Option<(Rigid, f64)> {
    let (first, second) = (*sizes.get(link.first)?, *sizes.get(link.second)?);
    let points: Vec<PointPair> = link
        .pairs
        .iter()
        .map(|pair| (centred(pair.from, first), centred(pair.to, second)))
        .collect();
    let on_cylinder: Vec<PointPair> = points
        .iter()
        .map(|&(a, b)| (to_cylinder(focal, a.0, a.1), to_cylinder(focal, b.0, b.1)))
        .collect();
    let error = |model: &Rigid, index: usize| {
        let (x, y) = model.apply(on_cylinder[index].0.0, on_cylinder[index].0.1);
        let (_, to) = points[index];
        from_cylinder(focal, x, y).map_or(f64::INFINITY, |(x, y)| (x - to.0).hypot(y - to.1))
    };
    let mut model = fit_rigid(&on_cylinder)?;
    for _ in 0..3 {
        let kept: Vec<PointPair> = (0..on_cylinder.len())
            .filter(|&index| error(&model, index) <= clip)
            .map(|index| on_cylinder[index])
            .collect();
        let Some(next) = fit_rigid(&kept) else { break };
        model = next;
    }
    let cost = (0..on_cylinder.len())
        .map(|index| error(&model, index).min(clip).powi(2))
        .sum();
    Some((model, cost))
}

fn long_side(sizes: &[(usize, usize)]) -> f64 {
    sizes
        .iter()
        .map(|&(width, height)| width.max(height))
        .max()
        .unwrap_or(0) as f64
}

/// The focal length, within 0.5 to 8 long sides, at which rigid motions on the cylinder explain the links best.
/// `None` without a link of two pairs or without photos.
pub fn search_focal(sizes: &[(usize, usize)], links: &[Link]) -> Option<f64> {
    let long = long_side(sizes);
    if long <= 0.0 || !links.iter().any(|link| link.pairs.len() >= 2) {
        return None;
    }
    let clip = CLIP_SHARE * long;
    let cost = |focal: f64| -> f64 {
        links
            .iter()
            .filter_map(|link| fit_link(focal, sizes, link, clip))
            .map(|(_, cost)| cost)
            .sum()
    };
    let (low, high) = (FOCAL_RANGE.0 * long, FOCAL_RANGE.1 * long);
    let step = |index: u32| low * (high / low).powf(f64::from(index) / f64::from(FOCAL_STEPS));
    let mut best = (f64::INFINITY, 0);
    for index in 0..=FOCAL_STEPS {
        let value = cost(step(index));
        if value < best.0 {
            best = (value, index);
        }
    }
    let (mut left, mut right) = (step(best.1.saturating_sub(1)), step((best.1 + 1).min(FOCAL_STEPS)));
    let ratio = (5.0_f64.sqrt() - 1.0) / 2.0;
    for _ in 0..GOLDEN_STEPS {
        let (a, b) = (right - ratio * (right - left), left + ratio * (right - left));
        if cost(a) <= cost(b) {
            right = b;
        } else {
            left = a;
        }
    }
    Some((left + right) / 2.0)
}

/// The maximum spanning tree of `count` photos over `edges` of `(first, second, weight)`, as indices into `edges`.
///
/// # Errors
/// The first photo outside the largest connected group (of equal groups, the one with the first photo).
pub fn spanning_tree(count: usize, edges: &[(usize, usize, usize)]) -> Result<Vec<usize>, usize> {
    fn root(parents: &[usize], mut node: usize) -> usize {
        while parents[node] != node {
            node = parents[node];
        }
        node
    }
    let mut parents: Vec<usize> = (0..count).collect();
    let mut sorted: Vec<usize> = (0..edges.len())
        .filter(|&i| edges[i].0 < count && edges[i].1 < count)
        .collect();
    // Stable: equal weights keep their input order.
    sorted.sort_by_key(|&i| std::cmp::Reverse(edges[i].2));
    let mut tree = Vec::new();
    for index in sorted {
        let (first, second, _) = edges[index];
        let (a, b) = (root(&parents, first), root(&parents, second));
        if a != b {
            parents[b] = a;
            tree.push(index);
        }
    }
    let mut members = vec![0_usize; count];
    for node in 0..count {
        members[root(&parents, node)] += 1;
    }
    let largest = members.iter().copied().max().unwrap_or(0);
    let main = (0..count)
        .map(|node| root(&parents, node))
        .find(|&group| members[group] == largest);
    match (0..count).find(|&node| Some(root(&parents, node)) != main) {
        Some(stray) => Err(stray),
        None => Ok(tree),
    }
}

fn check_count(count: usize) -> Result<(), PanoError> {
    if (MIN_PHOTOS..=MAX_PHOTOS).contains(&count) {
        Ok(())
    } else {
        Err(PanoError::PhotoCount(count))
    }
}

/// The tree of `links`, weighted by their pair counts, or the name of the photo it cannot reach.
fn tree_of(names: &[&str], links: &[Link]) -> Result<Vec<usize>, PanoError> {
    let edges: Vec<(usize, usize, usize)> = links
        .iter()
        .map(|link| (link.first, link.second, link.pairs.len()))
        // A motion needs two pairs.
        .map(|(first, second, pairs)| {
            if pairs < 2 {
                (first, first, 0)
            } else {
                (first, second, pairs)
            }
        })
        .collect();
    spanning_tree(names.len(), &edges).map_err(|stray| PanoError::Disconnected {
        photo: names[stray].to_owned(),
    })
}

/// The layout of photos of the given `sizes` from already matched `links`. Without `focal` it is searched for (see
/// [`search_focal`]).
///
/// # Errors
/// [`PanoError::PhotoCount`], [`PanoError::Disconnected`], [`PanoError::FrameMismatch`] when `names` and `sizes`
/// differ in length.
pub fn arrange_links(
    names: &[&str],
    sizes: &[(usize, usize)],
    links: &[Link],
    focal: Option<f64>,
) -> Result<PanoLayout, PanoError> {
    let count = sizes.len();
    check_count(count)?;
    if names.len() != count {
        return Err(PanoError::FrameMismatch);
    }
    let tree: Vec<Link> = tree_of(names, links)?.into_iter().map(|i| links[i].clone()).collect();
    let disconnected = || PanoError::Disconnected {
        photo: names[0].to_owned(),
    };
    let focal = focal
        .filter(|focal| focal.is_finite() && *focal > 0.0)
        .or_else(|| search_focal(sizes, &tree))
        .ok_or_else(disconnected)?;
    let clip = CLIP_SHARE * long_side(sizes);
    let mut motions = Vec::with_capacity(tree.len());
    for link in &tree {
        let (motion, _) = fit_link(focal, sizes, link, clip).ok_or_else(disconnected)?;
        motions.push((link.first, link.second, motion));
    }
    let mut placed: Vec<Option<Rigid>> = vec![None; count];
    placed[0] = Some(Rigid::default());
    // The tree connects all photos, so every pass places at least one more.
    for _ in 1..count {
        for &(first, second, motion) in &motions {
            match (placed[first], placed[second]) {
                (Some(known), None) => placed[second] = Some(motion.inverse().then(&known)),
                (None, Some(known)) => placed[first] = Some(motion.then(&known)),
                _ => {}
            }
        }
    }
    let placements: Vec<Rigid> = placed.into_iter().collect::<Option<_>>().ok_or_else(disconnected)?;
    let (placements, order) = level_and_order(placements, long_side(sizes));
    Ok(PanoLayout {
        focal,
        sizes: sizes.to_vec(),
        placements,
        order,
    })
}

/// Turns the row of photo centres level, orders the photos from left to right and moves the middle one to the origin.
/// Centres that are no row (too close from left to right, or steeper than 45 degrees) are not turned: their slope is
/// hand shake or a column, not the roll of the camera.
fn level_and_order(placements: Vec<Rigid>, long: f64) -> (Vec<Rigid>, Vec<usize>) {
    let count = placements.len() as f64;
    let mean_x = placements.iter().map(|p| p.x).sum::<f64>() / count;
    let mean_y = placements.iter().map(|p| p.y).sum::<f64>() / count;
    let (along, across) = placements.iter().fold((0.0_f64, 0.0_f64), |sums, p| {
        let dx = p.x - mean_x;
        (sums.0 + dx * dx, sums.1 + dx * (p.y - mean_y))
    });
    let left = placements.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let right = placements.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let row = right - left >= LEVEL_SPAN * long && along > 0.0 && across.abs() <= along;
    let tilt = if row { (across / along).atan() } else { 0.0 };
    let level = Rigid {
        angle: -tilt,
        x: 0.0,
        y: 0.0,
    };
    let mut placements: Vec<Rigid> = placements.iter().map(|p| p.then(&level)).collect();
    let mut order: Vec<usize> = (0..placements.len()).collect();
    order.sort_by(|&a, &b| placements[a].x.total_cmp(&placements[b].x));
    let middle = placements[order[(order.len() - 1) / 2]];
    for placement in &mut placements {
        placement.x -= middle.x;
        placement.y -= middle.y;
    }
    (placements, order)
}

/// A pair of photos that match, with the homography between them and the pairs it explains.
struct Candidate {
    first: usize,
    second: usize,
    homography: Homography,
    inliers: Vec<PointPair>,
}

/// The layout of 2 to [`MAX_PHOTOS`] upright photos of one row, given in any order.
///
/// # Errors
/// [`PanoError::PhotoCount`], [`PanoError::Analysis`], [`PanoError::Disconnected`].
pub fn arrange(photos: &[PanoPhoto<'_>]) -> Result<PanoLayout, PanoError> {
    check_count(photos.len())?;
    let mut views = Vec::with_capacity(photos.len());
    let mut features: Vec<FrameFeatures> = Vec::with_capacity(photos.len());
    for photo in photos {
        views.push(LumaView::new(photo.pixels)?);
        features.push(analyse(photo.pixels)?);
    }
    let scale = features.iter().map(FrameFeatures::pixel_scale).fold(1.0, f64::max);
    // A turned camera is exactly a homography, so it selects the inliers before the focal length is known.
    let mut candidates = Vec::new();
    for (first, one) in features.iter().enumerate() {
        for (second, other) in features.iter().enumerate().skip(first + 1) {
            let pairs = match_features(one, other);
            let Some(fit) = ransac(&pairs, TOLERANCE * scale, RANSAC_SEED) else {
                continue;
            };
            if accepts(fit.inliers.len(), pairs.len()) {
                candidates.push(Candidate {
                    first,
                    second,
                    homography: fit.homography,
                    inliers: fit.inliers.iter().map(|&i| pairs[i]).collect(),
                });
            }
        }
    }
    let names: Vec<&str> = photos.iter().map(|photo| photo.name).collect();
    let coarse: Vec<Link> = candidates
        .iter()
        .map(|candidate| Link {
            first: candidate.first,
            second: candidate.second,
            pairs: candidate.inliers.clone(),
        })
        .collect();
    let links: Vec<Link> = tree_of(&names, &coarse)?
        .into_iter()
        .map(|index| {
            let candidate = &candidates[index];
            let (first, second) = (candidate.first, candidate.second);
            let inliers = &candidate.inliers;
            let count = inliers.len().min(REFINE_POINTS);
            let refined: Vec<PointPair> = (0..count)
                .filter_map(|i| {
                    let from = inliers[i * inliers.len() / count].from;
                    refine_point(&views[first], &views[second], &candidate.homography, from, scale)
                })
                .collect();
            Link {
                first,
                second,
                pairs: if refined.len() >= MIN_REFINED {
                    refined
                } else {
                    inliers.clone()
                },
            }
        })
        .collect();
    let sizes: Vec<(usize, usize)> = features.iter().map(|f| (f.width(), f.height())).collect();
    let mut focals: Vec<f64> = photos
        .iter()
        .zip(&sizes)
        .filter_map(|(photo, &(width, height))| focal_from_35mm(photo.focal_35mm?, width, height))
        .collect();
    focals.sort_by(f64::total_cmp);
    arrange_links(&names, &sizes, &links, focals.get(focals.len() / 2).copied())
}
