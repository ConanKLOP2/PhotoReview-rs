//! Alignment of the exposure fusion (`pr_imaging::merge`, Rust-only): synthetic scenes with a known motion.

use pr_imaging::merge::AlignError;
use pr_imaging::merge::align::{
    Alignment, Homography, PointPair, accepts, align, fit_homography, near_rotation, ransac, refit, spreads,
};
use pr_imaging::merge::features::{FrameFeatures, analyse};
use pr_imaging::merge::gray::GrayImage;
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// SplitMix64, for repeatable scenes.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % bound
    }
}

struct Scene {
    width: usize,
    data: Vec<u8>,
}

/// Grey rectangles of side `smallest..smallest + span` on a mid grey canvas.
fn scene(width: usize, height: usize, rectangles: usize, smallest: u64, span: u64, seed: u64) -> Scene {
    let mut random = Random(seed);
    let mut data = vec![128_u8; width * height];
    for _ in 0..rectangles {
        let left = random.below(width as u64) as usize;
        let top = random.below(height as u64) as usize;
        let right = (left + (smallest + random.below(span)) as usize).min(width);
        let bottom = (top + (smallest + random.below(span)) as usize).min(height);
        let grey = random.below(256) as u8;
        for row in top..bottom {
            data[row * width + left..row * width + right].fill(grey);
        }
    }
    Scene { width, data }
}

fn picture(width: usize, height: usize, mut grey: impl FnMut(usize, usize) -> u8) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(width as i32, height as i32, PixelLayout::Bgr32).unwrap();
    for y in 0..height {
        for (x, pixel) in pixels.get_row_mut(y as i32).unwrap().chunks_exact_mut(4).enumerate() {
            let value = grey(x, y);
            pixel.copy_from_slice(&[value, value, value, 255]);
        }
    }
    pixels
}

/// The reference window at (40, 40) and the moving window at (3, 52): the content sits (37, -12) further in the moving
/// frame.
fn shifted_pair(scene: &Scene, width: usize, height: usize, divisor: u8) -> (PixelBuffer, PixelBuffer) {
    let at = |x: usize, y: usize| scene.data[y * scene.width + x];
    let reference = picture(width, height, |x, y| at(x + 40, y + 40));
    let moving = picture(width, height, |x, y| at(x + 3, y + 52) / divisor);
    (reference, moving)
}

fn aligned(reference: &PixelBuffer, moving: &PixelBuffer) -> Result<(Alignment, FrameFeatures), AlignError> {
    let reference_features = analyse(reference)?;
    let moving_features = analyse(moving)?;
    let alignment = align(reference, &reference_features, moving, &moving_features)?;
    Ok((alignment, reference_features))
}

fn assert_shift(homography: &Homography, width: usize, height: usize) {
    for x in [0.0, width as f64 / 2.0, width as f64 - 1.0] {
        for y in [0.0, height as f64 / 2.0, height as f64 - 1.0] {
            let (u, v) = homography.map(x, y).unwrap();
            let error = (u - x - 37.0).hypot(v - y + 12.0);
            assert!(error < 0.5, "({x}, {y}) is {error} px off");
        }
    }
}

fn truth() -> Homography {
    Homography::new([1.02, 0.015, 35.0, -0.012, 0.99, -22.0, 0.000_004, -0.000_003, 1.0])
}

/// 200 pairs under [`truth`] with half a pixel of noise, two of every five replaced by random points.
fn noisy_pairs() -> Vec<PointPair> {
    let mut random = Random(5);
    (0..200)
        .map(|i| {
            let x = random.below(4000) as f64;
            let y = random.below(3000) as f64;
            let (u, v) = truth().map(x, y).unwrap();
            let noise_x = (random.below(1001) as f64 - 500.0) / 1000.0;
            let noise_y = (random.below(1001) as f64 - 500.0) / 1000.0;
            let to = if i % 5 < 2 {
                let u = random.below(4000) as f64;
                (u, random.below(3000) as f64)
            } else {
                (u + noise_x, v + noise_y)
            };
            PointPair { from: (x, y), to }
        })
        .collect()
}

#[test]
fn fit_homography_of_four_exact_pairs_recovers_it() {
    let pairs: Vec<PointPair> = [(0.0, 0.0), (4000.0, 100.0), (3900.0, 3000.0), (50.0, 2900.0)]
        .into_iter()
        .map(|from: (f64, f64)| PointPair {
            from,
            to: truth().map(from.0, from.1).unwrap(),
        })
        .collect();
    let model = fit_homography(&pairs).unwrap();
    for (found, expected) in model.elements().into_iter().zip(truth().elements()) {
        assert!((found - expected).abs() < 1e-8, "{found} instead of {expected}");
    }
}

#[test]
fn fit_homography_of_three_or_collinear_pairs_is_refused() {
    let line: Vec<PointPair> = (0..4)
        .map(|i| {
            let point = (f64::from(i), f64::from(i));
            PointPair { from: point, to: point }
        })
        .collect();
    assert_eq!(fit_homography(&line), None);
    assert_eq!(fit_homography(&line[..3]), None);
    assert_eq!(ransac(&line[..3], 3.0, 1), None);
    assert_eq!(ransac(&line, 3.0, 1), None);
}

#[test]
fn ransac_with_40_percent_outliers_is_within_0_3_px() {
    let fit = ransac(&noisy_pairs(), 3.0, 1).unwrap();
    assert_eq!(fit.inliers.len(), 120);
    for x in [0.0, 2000.0, 3999.0] {
        for y in [0.0, 1500.0, 2999.0] {
            let (u, v) = fit.homography.map(x, y).unwrap();
            let (expected_u, expected_v) = truth().map(x, y).unwrap();
            assert!((u - expected_u).hypot(v - expected_v) < 0.3);
        }
    }
}

#[test]
fn ransac_with_the_same_seed_gives_the_same_bytes() {
    let bits = || {
        let fit = ransac(&noisy_pairs(), 3.0, 7).unwrap();
        (fit.homography.elements().map(f64::to_bits), fit.inliers)
    };
    assert_eq!(bits(), bits());
}

#[test]
fn accepts_needs_20_inliers_and_more_than_8_plus_30_percent() {
    assert!(accepts(20, 0));
    assert!(!accepts(19, 0));
    assert!(accepts(20, 39));
    assert!(!accepts(20, 40));
    assert!(!accepts(300, 1000));
}

#[test]
fn near_rotation_refuses_scale_mirror_and_strong_perspective() {
    let check = |elements| near_rotation(&Homography::new(elements), 640, 480);
    assert!(check(Homography::IDENTITY.elements()));
    assert!(check([1.0, -0.05, 37.0, 0.05, 1.0, -12.0, 0.0, 0.0, 1.0]));
    assert!(!check([1.5, 0.0, 0.0, 0.0, 1.5, 0.0, 0.0, 0.0, 1.0]));
    assert!(!check([-1.0, 0.0, 639.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]));
    assert!(!check([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.002, 0.0, 1.0]));
}

#[test]
fn spreads_needs_a_box_over_15_percent_of_the_frame() {
    let boxed = |width, height| spreads([(100.0, 200.0), (100.0 + width, 200.0 + height)], 4000, 3000);
    assert!(boxed(1801.0, 1000.0));
    assert!(!boxed(1799.0, 1000.0));
    assert!(boxed(4000.0, 451.0));
    assert!(!boxed(4000.0, 449.0));
    assert!(!spreads([], 4000, 3000));
}

#[test]
fn align_with_detail_in_one_corner_only_is_refused() {
    let detail = scene(200, 150, 120, 6, 30, 7);
    // The detail covers 10 % of the 640 x 480 frame; everything else is flat.
    let at = |x: usize, y: usize| match (x.checked_sub(40), y.checked_sub(40)) {
        (Some(x), Some(y)) if x < 200 && y < 150 => detail.data[y * detail.width + x],
        _ => 128,
    };
    let reference = picture(640, 480, at);
    let moving = picture(640, 480, |x, y| at(x.saturating_sub(12), y + 8));
    let result = aligned(&reference, &moving);
    // Enough pairs agree, so only their spread refuses it.
    assert!(
        matches!(result, Err(AlignError::TooFewMatches { inliers, matches }) if accepts(inliers, matches)),
        "{result:?}"
    );
}

/// A 6 x 5 lattice of points from `(0, 0)`, `step_x` and `step_y` apart, carried by `model`.
fn lattice(model: &Homography, step_x: f64, step_y: f64) -> Vec<PointPair> {
    (0..30)
        .map(|i| {
            let from = (f64::from(i % 6) * step_x, f64::from(i / 6) * step_y);
            PointPair {
                from,
                to: model.map(from.0, from.1).unwrap(),
            }
        })
        .collect()
}

#[test]
fn refit_of_points_in_one_corner_that_drift_far_away_is_refused() {
    // Scales by 1.05 about (150, 150): at most 7.5 px off among the points, over 100 px off at the far corner.
    let local = Homography::new([1.05, 0.0, -7.5, 0.0, 1.05, -7.5, 0.0, 0.0, 1.0]);
    assert!(near_rotation(&local, 4000, 3000));
    let measured = lattice(&local, 60.0, 75.0);
    assert_eq!(refit(&Homography::IDENTITY, &measured, 1.0, 4000, 3000), None);
    // The same points are accepted against a coarse model that agrees at the corners.
    let fit = refit(&local, &measured, 1.0, 4000, 3000).unwrap();
    assert_eq!(fit.inliers.len(), 30);
}

#[test]
fn refit_allows_twice_the_coarse_tolerance_at_the_corners() {
    let shift = |x| Homography::new([1.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    let accepted = |x, scale| {
        let measured = lattice(&shift(x), 700.0, 700.0);
        refit(&Homography::IDENTITY, &measured, scale, 4000, 3000).is_some()
    };
    assert!(accepted(5.9, 1.0));
    assert!(!accepted(6.1, 1.0));
    assert!(accepted(11.9, 2.0));
    assert!(!accepted(12.1, 2.0));
}

#[test]
fn refit_needs_12_agreeing_points() {
    let measured = lattice(&Homography::IDENTITY, 700.0, 700.0);
    assert!(refit(&Homography::IDENTITY, &measured[..12], 1.0, 4000, 3000).is_some());
    assert_eq!(refit(&Homography::IDENTITY, &measured[..11], 1.0, 4000, 3000), None);
}

#[test]
fn align_of_a_stretched_frame_is_not_a_rotation() {
    let scene = scene(720, 560, 700, 6, 50, 7);
    let at = |x: usize, y: usize| scene.data[y * scene.width + x];
    let reference = picture(640, 480, |x, y| at(x + 40, y + 40));
    // 1.3 times as wide, above the limit of 1.25.
    let moving = picture(640, 480, |x, y| at((x as f64 / 1.3) as usize + 40, y + 40));
    let result = aligned(&reference, &moving);
    assert!(matches!(result, Err(AlignError::NotARotation)), "{result:?}");
}

#[test]
fn gray_image_is_reduced_to_the_analysis_size() {
    let gray = GrayImage::from_pixels(&picture(2000, 1500, |_, _| 77)).unwrap();
    assert_eq!((gray.width(), gray.height()), (1414, 1060));
    assert!(gray.data().iter().all(|&value| value == 77));
}

#[test]
fn gray_image_equalise_spreads_the_values() {
    let mut gray = GrayImage::new(4, 1, vec![10, 10, 20, 30]).unwrap();
    gray.equalise();
    assert_eq!(gray.data(), [0, 0, 128, 255]);
    assert_eq!(GrayImage::new(3, 2, vec![0; 5]), None);
}

#[test]
fn analyse_of_a_disposed_buffer_is_an_error() {
    let mut pixels = picture(64, 64, |_, _| 0);
    pixels.dispose();
    assert_eq!(analyse(&pixels), Err(AlignError::Pixels(PixelBufferError::Disposed)));
}

#[test]
fn align_shifted_frames_within_half_a_pixel() {
    let scene = scene(720, 560, 700, 6, 50, 7);
    let (reference, moving) = shifted_pair(&scene, 640, 480, 1);
    let (alignment, features) = aligned(&reference, &moving).unwrap();
    assert_eq!((features.width(), features.height()), (640, 480));
    assert!(accepts(alignment.inliers, alignment.matches));
    assert!(alignment.refined >= 12);
    assert_shift(&alignment.homography, 640, 480);
}

#[test]
fn align_shifted_frames_at_half_brightness_within_half_a_pixel() {
    let scene = scene(720, 560, 700, 6, 50, 7);
    let (reference, moving) = shifted_pair(&scene, 640, 480, 2);
    let (alignment, _) = aligned(&reference, &moving).unwrap();
    assert_shift(&alignment.homography, 640, 480);
}

#[test]
fn align_reduced_analysis_refines_at_full_resolution() {
    let scene = scene(1680, 1280, 900, 12, 110, 9);
    let (reference, moving) = shifted_pair(&scene, 1600, 1200, 1);
    let (alignment, features) = aligned(&reference, &moving).unwrap();
    assert!(features.pixel_scale() > 1.1);
    assert!(
        features
            .points()
            .iter()
            .all(|point| point.x < 1600.0 && point.y < 1200.0)
    );
    assert!(alignment.refined >= 12);
    assert_shift(&alignment.homography, 1600, 1200);
}

#[test]
fn align_twice_gives_the_same_bytes() {
    let scene = scene(720, 560, 700, 6, 50, 7);
    let (reference, moving) = shifted_pair(&scene, 640, 480, 1);
    let bits = || {
        let (alignment, _) = aligned(&reference, &moving).unwrap();
        alignment.homography.elements().map(f64::to_bits)
    };
    assert_eq!(bits(), bits());
}

#[test]
fn align_of_a_plain_sky_is_refused() {
    let smooth = |_: usize, y: usize| (150 + y / 8) as u8;
    let result = aligned(&picture(640, 480, smooth), &picture(640, 480, smooth));
    assert!(matches!(result, Err(AlignError::TooFewMatches { .. })), "{result:?}");

    let noisy = |seed| {
        let mut random = Random(seed);
        picture(640, 480, move |_, y| (150 + y as u64 / 8 + random.below(5)) as u8)
    };
    let result = aligned(&noisy(11), &noisy(12));
    assert!(matches!(result, Err(AlignError::TooFewMatches { .. })), "{result:?}");
}
