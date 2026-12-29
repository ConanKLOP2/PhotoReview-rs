//! Automatic upright on synthetic pictures (Rust-only): flat patterns seen by the camera of the perspective with known
//! values, so the values to find are known. Not a claim about photos.

use pr_core::sync::CancelToken;
use pr_imaging::develop::auto_upright::{AutoUprightError, AutoUprightMode, auto_upright};
use pr_imaging::develop::upright::Upright;
use pr_imaging::develop::{Geometry, Look, Perspective};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const WIDTH: i32 = 900;
const HEIGHT: i32 = 600;

/// Whether the point `(u, v)` of the straight scene (shares of the picture) is dark.
type Scene = fn(f64, f64) -> bool;

fn bar(value: f64, at: f64, half: f64) -> bool {
    (value - at).abs() < half
}

/// Uprights of a facade.
fn posts(u: f64, v: f64) -> bool {
    (0.12..0.88).contains(&v) && [0.12, 0.31, 0.47, 0.68, 0.87].iter().any(|&at| bar(u, at, 0.02))
}

/// Floors of a facade.
fn floors(u: f64, v: f64) -> bool {
    (0.08..0.92).contains(&u) && [0.2, 0.42, 0.63, 0.82].iter().any(|&at| bar(v, at, 0.022))
}

fn facade(u: f64, v: f64) -> bool {
    posts(u, v) || floors(u, v)
}

fn nothing(_: f64, _: f64) -> bool {
    false
}

/// Bars of one direction each at its own lean: nothing agrees.
fn diagonals(u: f64, v: f64) -> bool {
    let (x, y) = (u * 1.5, v);
    [
        (0.25, 0.3, 38.0_f64),
        (0.5, 0.7, -52.0),
        (0.9, 0.4, 13.0),
        (1.2, 0.6, -14.0),
        (0.7, 0.2, 63.0),
        (1.0, 0.8, -31.0),
    ]
    .iter()
    .any(|&(cx, cy, degrees)| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let (dx, dy) = (x - cx, y - cy);
        (dx * cos + dy * sin).abs() < 0.3 && (dy * cos - dx * sin).abs() < 0.012
    })
}

/// A facade with strong slanted beams across it.
fn facade_with_diagonals(u: f64, v: f64) -> bool {
    facade(u, v) || (bar(v - 0.5 * u, 0.25, 0.008) && u < 0.5) || (bar(v + 0.7 * u, 0.9, 0.008) && u > 0.5)
}

fn camera(straighten: i32, vertical: i16, horizontal: i16) -> Geometry {
    Geometry {
        straighten,
        perspective: Perspective {
            vertical,
            horizontal,
            ..Perspective::default()
        },
        ..Geometry::default()
    }
}

/// The photo of `scene` whose corrected picture under `truth` shows it straight, with `noise` grey levels of noise.
fn photo(scene: Scene, truth: Geometry, noise: i32) -> PixelBuffer {
    let look = Look {
        geometry: truth,
        ..Look::default()
    };
    let map = look.point_map(WIDTH, HEIGHT);
    let (width, height) = look.size(WIDTH, HEIGHT);
    let turned = truth.turns % 2 == 1;
    let (width, height) = if turned { (height, width) } else { (width, height) };
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("buffer");
    let stride = usize::try_from(buffer.stride()).expect("stride");
    let mut state = 12_345_u32;
    for (y, line) in buffer.bytes_mut().expect("bytes").chunks_mut(stride).enumerate() {
        for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
            let mut dark = 0;
            for part in 0..9 {
                let at = |value: usize, step: i32| value as f64 + f64::from(step - 1) / 3.0;
                let (u, v) = map.shown(at(x, part % 3), at(y, part / 3));
                dark += i32::from(scene(u / f64::from(width), v / f64::from(height)));
            }
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let spread = i32::try_from(state >> 16).expect("small") % (2 * noise + 1) - noise;
            let grey = (200 - dark * 16 + spread).clamp(0, 255) as u8;
            pixel.copy_from_slice(&[grey, grey, grey, 255]);
        }
    }
    buffer
}

fn run(picture: &PixelBuffer, look: &Look, mode: AutoUprightMode) -> Result<Upright, AutoUprightError> {
    auto_upright(picture, look, mode, &CancelToken::new())
}

fn near(found: i32, wanted: i32, slack: i32, what: &str) {
    assert!((found - wanted).abs() <= slack, "{what}: {found}, wanted {wanted}");
}

#[test]
fn level_finds_the_tilt_of_the_camera() {
    for tilt in [-700, -150, 250, 900] {
        for noise in [0, 12] {
            let picture = photo(facade, camera(tilt, 0, 0), noise);
            let found = run(&picture, &Look::default(), AutoUprightMode::Level)
                .unwrap_or_else(|error| panic!("{tilt} {noise}: {error:?}"));
            near(found.straighten, tilt, 20, "straighten");
            assert_eq!((found.vertical, found.horizontal), (0, 0));
        }
    }
}

#[test]
fn vertical_finds_the_convergence() {
    for (tilt, vertical) in [(0, 1200), (300, -900), (-200, 600)] {
        for noise in [0, 10] {
            let picture = photo(posts, camera(tilt, vertical, 0), noise);
            let found = run(&picture, &Look::default(), AutoUprightMode::Vertical)
                .unwrap_or_else(|error| panic!("{tilt} {vertical} {noise}: {error:?}"));
            near(i32::from(found.vertical), i32::from(vertical), 100, "vertical");
            near(found.straighten, tilt, 40, "straighten");
            assert_eq!(found.horizontal, 0);
        }
    }
}

#[test]
fn full_finds_both_angles() {
    let picture = photo(facade, camera(200, 900, -700), 6);
    let found = run(&picture, &Look::default(), AutoUprightMode::Full).expect("found");
    near(i32::from(found.vertical), 900, 150, "vertical");
    near(i32::from(found.horizontal), -700, 150, "horizontal");
    near(found.straighten, 200, 60, "straighten");
}

#[test]
fn a_turned_photo_corrects_what_is_upright_on_screen() {
    let truth = Geometry {
        turns: 1,
        ..camera(0, 0, 1000)
    };
    // The posts of the screen are level bars of the captured photo.
    let picture = photo(posts, truth, 0);
    let look = Look {
        geometry: Geometry {
            turns: 1,
            ..Geometry::default()
        },
        ..Look::default()
    };
    let found = run(&picture, &look, AutoUprightMode::Vertical).expect("found");
    near(i32::from(found.horizontal), 1000, 120, "horizontal");
    assert_eq!(found.vertical, 0);
}

#[test]
fn the_answer_applied_is_already_straight() {
    let picture = photo(facade, camera(300, 800, 0), 0);
    let found = run(&picture, &Look::default(), AutoUprightMode::Vertical).expect("found");
    let after = Look {
        geometry: Geometry {
            straighten: found.straighten,
            perspective: Perspective {
                vertical: found.vertical,
                horizontal: found.horizontal,
                focal: found.focal,
                ..Perspective::default()
            },
            ..Geometry::default()
        },
        ..Look::default()
    };
    assert_eq!(
        run(&picture, &after, AutoUprightMode::Vertical),
        Err(AutoUprightError::Straight)
    );
    let level = photo(facade, camera(0, 0, 0), 4);
    for mode in [AutoUprightMode::Level, AutoUprightMode::Vertical, AutoUprightMode::Full] {
        assert_eq!(
            run(&level, &Look::default(), mode),
            Err(AutoUprightError::Straight),
            "{mode:?}"
        );
    }
}

#[test]
fn no_lines_noise_and_misleading_diagonals_give_nothing() {
    let look = Look::default();
    for (name, scene, noise) in [
        ("flat", nothing as Scene, 0),
        ("noise", nothing as Scene, 60),
        ("diagonals", diagonals as Scene, 4),
    ] {
        let picture = photo(scene, camera(0, 0, 0), noise);
        for mode in [AutoUprightMode::Level, AutoUprightMode::Vertical, AutoUprightMode::Full] {
            let found = run(&picture, &look, mode);
            assert_eq!(found, Err(AutoUprightError::Weak), "{name} {mode:?}");
        }
    }
}

#[test]
fn beams_across_a_tilted_facade_do_not_mislead() {
    let picture = photo(facade_with_diagonals, camera(350, 0, 0), 4);
    let found = run(&picture, &Look::default(), AutoUprightMode::Level).expect("found");
    near(found.straighten, 350, 20, "straighten");
}

#[test]
fn vertical_needs_upright_lines_and_full_both_directions() {
    let picture = photo(floors, camera(0, 700, 0), 0);
    assert_eq!(
        run(&picture, &Look::default(), AutoUprightMode::Vertical),
        Err(AutoUprightError::Weak)
    );
    let picture = photo(posts, camera(0, 900, 0), 0);
    assert_eq!(
        run(&picture, &Look::default(), AutoUprightMode::Full),
        Err(AutoUprightError::Weak)
    );
}

#[test]
fn a_canceled_search_says_so() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let picture = photo(facade, camera(300, 0, 0), 0);
    let answer = auto_upright(&picture, &Look::default(), AutoUprightMode::Level, &cancel);
    assert_eq!(answer, Err(AutoUprightError::Canceled));
}
