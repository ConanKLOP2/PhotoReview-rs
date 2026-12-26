//! Where the pixels of a rendered picture lie in the photo (Rust-only).

use pr_imaging::develop::render::render_look;
use pr_imaging::develop::{CropRecipe, Geometry, Look};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// A picture whose pixel `(x, y)` has `step * x` in blue and `step * y` in green.
fn coordinates(width: i32, height: i32, step: i32) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, pixel) in (0..width).zip(row.chunks_exact_mut(4)) {
            let level = |value: i32| u8::try_from(value * step).expect("level");
            pixel.copy_from_slice(&[level(x), level(y), 0, 255]);
        }
    }
    buffer
}

fn looks(straighten: &[i32]) -> Vec<Look> {
    let crop = CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 700,
        offset_x: 1000,
        offset_y: -500,
    };
    let mut looks = Vec::new();
    for &straighten in straighten {
        for turns in 0..4 {
            for crop in [None, Some(crop)] {
                looks.push(Look {
                    geometry: Geometry {
                        turns,
                        straighten,
                        ..Geometry::default()
                    },
                    crop,
                    ..Look::default()
                });
            }
        }
    }
    looks
}

/// Calls `check(x, y, blue, green)` for every pixel of the picture `look` makes of `source`.
fn each_shown_pixel(source: &PixelBuffer, look: &Look, mut check: impl FnMut(i32, i32, u8, u8)) {
    let rendered = render_look(source, look).expect("render");
    let shown = rendered.as_ref().unwrap_or(source);
    for y in 0..shown.height() {
        let row = shown.get_row(y).expect("row");
        for (x, pixel) in (0..shown.width()).zip(row.chunks_exact(4)) {
            check(x, y, pixel[0], pixel[1]);
        }
    }
}

#[test]
fn without_an_angle_the_source_point_is_the_copied_pixel() {
    let (width, height) = (61, 43);
    let source = coordinates(width, height, 1);
    for look in looks(&[0]) {
        each_shown_pixel(&source, &look, |x, y, blue, green| {
            let from = look.source_point(f64::from(x), f64::from(y), width, height);
            assert_eq!(from, (f64::from(blue), f64::from(green)), "{look:?} ({x}, {y})");
        });
    }
}

/// A cubic reproduces a linear ramp, so each pixel tells the position it was sampled at.
#[test]
fn with_an_angle_the_source_point_is_the_sampled_position() {
    let (width, height) = (60, 40);
    let source = coordinates(width, height, 4);
    for look in looks(&[-700, 333]) {
        let mut checked = 0;
        each_shown_pixel(&source, &look, |x, y, blue, green| {
            let (from_x, from_y) = look.source_point(f64::from(x), f64::from(y), width, height);
            // Nearer the edge a tap is repeated and the ramp bends.
            if !(1.0..f64::from(width - 2)).contains(&from_x) || !(1.0..f64::from(height - 2)).contains(&from_y) {
                return;
            }
            assert!(
                (f64::from(blue) - 4.0 * from_x).abs() <= 0.51 && (f64::from(green) - 4.0 * from_y).abs() <= 0.51,
                "{look:?} ({x}, {y}): {blue}, {green} for {from_x}, {from_y}"
            );
            checked += 1;
        });
        assert!(checked > 100, "{look:?}: {checked}");
    }
}

#[test]
fn the_first_pixel_of_a_quarter_turn_is_the_bottom_left_of_the_photo() {
    let look = Look {
        geometry: Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        },
        ..Look::default()
    };
    assert_eq!(look.source_point(0.0, 0.0, 4, 2), (0.0, 1.0));
    assert_eq!(look.shown_point(0.0, 1.0, 4, 2), (0.0, 0.0));
}

#[test]
fn a_shown_point_of_a_source_point_is_the_point_itself() {
    for look in looks(&[-1500, -1, 0, 250, 1500]) {
        for (width, height) in [(4, 2), (6000, 4000), (4000, 6000)] {
            for (x, y) in [(0.0, 0.0), (1.25, 0.75), (1234.5, 987.25), (-3.0, 5000.0)] {
                let (from_x, from_y) = look.source_point(x, y, width, height);
                let (back_x, back_y) = look.shown_point(from_x, from_y, width, height);
                assert!(
                    (back_x - x).abs() < 0.01 && (back_y - y).abs() < 0.01,
                    "{look:?} {width}x{height} ({x}, {y}): ({back_x}, {back_y})"
                );
            }
        }
    }
}

#[test]
fn a_photo_of_unknown_size_keeps_the_point() {
    let look = Look {
        geometry: Geometry {
            turns: 1,
            straighten: 100,
            ..Geometry::default()
        },
        ..Look::default()
    };
    assert_eq!(look.source_point(3.0, 4.0, 0, 10), (3.0, 4.0));
    assert_eq!(look.shown_point(3.0, 4.0, 10, -1), (3.0, 4.0));
}
