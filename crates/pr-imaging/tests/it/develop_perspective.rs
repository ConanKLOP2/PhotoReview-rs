//! Perspective correction in the one resample of a photo (Rust-only). The sizes and the columns of the trapezoid were
//! checked with a separate script of the same formulas.

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape, Spot, SpotMode};
use pr_core::edit::recipe::EditRecipe;
use pr_imaging::develop::render::render_look;
use pr_imaging::develop::{CropRecipe, DevelopTone, Geometry, Grain, LensRecipe, Look, Perspective};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const WIDTH: i32 = 400;
const HEIGHT: i32 = 300;

fn tilted(turns: i32, straighten: i32, vertical: i16, horizontal: i16) -> Geometry {
    Geometry {
        turns,
        straighten,
        perspective: Perspective {
            vertical,
            horizontal,
            ..Perspective::default()
        },
    }
}

fn shaped(geometry: Geometry) -> Look {
    Look {
        geometry,
        ..Look::default()
    }
}

fn filled(width: i32, height: i32, value: impl Fn(i32, i32) -> u8) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, pixel) in (0..width).zip(row.chunks_exact_mut(4)) {
            let level = value(x, y);
            pixel.copy_from_slice(&[level, level, level, 255]);
        }
    }
    buffer
}

fn flat() -> PixelBuffer {
    filled(WIDTH, HEIGHT, |_, _| 128)
}

fn rendered(source: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(source, look).expect("render").expect("changed")
}

fn pixel(buffer: &PixelBuffer, x: i32, y: i32) -> [u8; 4] {
    let at = usize::try_from(x).expect("column") * 4;
    let mut pixel = [0; 4];
    pixel.copy_from_slice(&buffer.get_row(y).expect("row")[at..at + 4]);
    pixel
}

/// The whole pixel nearest to a position, inside a `WIDTH` x `HEIGHT` picture.
fn nearest((x, y): (f64, f64)) -> (i32, i32) {
    (
        (x.round() as i32).clamp(0, WIDTH - 1),
        (y.round() as i32).clamp(0, HEIGHT - 1),
    )
}

#[test]
fn values_that_belong_to_nothing_leave_the_picture_as_it_is() {
    let geometry = Geometry {
        perspective: Perspective {
            focal: 300,
            offset_x: 50,
            offset_y: -50,
            ..Perspective::default()
        },
        ..Geometry::default()
    };
    let look = shaped(geometry);

    assert!(!look.reshapes());
    assert_eq!(look.size(WIDTH, HEIGHT), (WIDTH, HEIGHT));
    assert!(render_look(&flat(), &look).expect("render").is_none());
}

#[test]
fn the_picture_has_the_size_the_look_names() {
    let look = shaped(tilted(0, 0, 2000, 0));
    let picture = rendered(&flat(), &look);

    assert_eq!((picture.width(), picture.height()), (364, 273));
    assert_eq!(look.size(WIDTH, HEIGHT), (364, 273));
    let turned = shaped(tilted(1, 0, 2000, 0));
    assert_eq!(turned.size(WIDTH, HEIGHT), (273, 364));
}

/// The expected positions come from a separate script of the same formulas.
#[test]
fn each_value_moves_the_picture_its_own_way() {
    let with = |perspective: Perspective| {
        shaped(Geometry {
            perspective,
            ..Geometry::default()
        })
    };
    let check = |look: &Look, (x, y): (i32, i32), (from_x, from_y): (f64, f64)| {
        let at = look.source_point(f64::from(x), f64::from(y), WIDTH, HEIGHT);
        assert!(
            (at.0 - from_x).abs() < 1e-3 && (at.1 - from_y).abs() < 1e-3,
            "{:?} ({x}, {y}): {at:?} for ({from_x}, {from_y})",
            look.geometry.perspective
        );
    };

    for (offset_x, offset_y, corner) in [(0, 0, (100.0, 75.0)), (100, 0, (200.0, 75.0)), (0, -100, (100.0, 0.0))] {
        let scaled = with(Perspective {
            scale: 100,
            offset_x,
            offset_y,
            ..Perspective::default()
        });
        assert_eq!(scaled.size(WIDTH, HEIGHT), (200, 150));
        check(&scaled, (0, 0), corner);
    }

    let wide = with(Perspective {
        aspect: 100,
        ..Perspective::default()
    });
    assert_eq!(wide.size(WIDTH, HEIGHT), (282, 212));
    check(&wide, (0, 0), (100.151, 0.300));

    // Positive widens the left: less of the photo's left side fills the height of the picture.
    let turned = with(Perspective {
        horizontal: 2000,
        ..Perspective::default()
    });
    assert_eq!(turned.size(WIDTH, HEIGHT), (362, 272));
    check(&turned, (0, 0), (-0.032, 45.490));
    check(&turned, (0, 271), (-0.032, 253.510));
    check(&turned, (361, 0), (286.854, 0.214));
}

/// Two lines that meet above the photo, as the sides of a building seen from below, come out upright.
#[test]
fn a_drawn_trapezoid_becomes_parallel() {
    let (angle, focal) = (20.0_f64.to_radians(), 1.25);
    let diagonal = f64::from(WIDTH).hypot(f64::from(HEIGHT)) / 2.0;
    let source = filled(WIDTH, HEIGHT, |x, y| {
        let a = (f64::from(x) + 0.5 - f64::from(WIDTH) / 2.0) / diagonal;
        let b = (f64::from(y) + 0.5 - f64::from(HEIGHT) / 2.0) / diagonal;
        if (a / (1.0 + b * angle.tan() / focal)).abs() < 0.4 {
            255
        } else {
            0
        }
    });
    let picture = rendered(&source, &shaped(tilted(0, 0, 2000, 0)));

    let edges: Vec<(i32, i32)> = (0..picture.height())
        .map(|y| {
            let white: Vec<i32> = (0..picture.width())
                .filter(|&x| pixel(&picture, x, y)[0] > 127)
                .collect();
            (*white.first().expect("white"), *white.last().expect("white"))
        })
        .collect();

    assert!(spread(edges.iter().map(|edge| edge.0)) <= 3, "{edges:?}");
    assert!(spread(edges.iter().map(|edge| edge.1)) <= 3, "{edges:?}");
}

fn spread(values: impl Iterator<Item = i32>) -> i32 {
    let values: Vec<i32> = values.collect();
    values.iter().max().expect("rows") - values.iter().min().expect("rows")
}

#[test]
fn a_shown_point_of_a_source_point_is_the_point_itself_with_and_without_a_lens() {
    let bent = LensRecipe {
        distortion: 40,
        ca_red: 30,
        ..LensRecipe::default()
    };
    for lens in [LensRecipe::default(), bent] {
        for turns in 0..4 {
            let look = Look {
                geometry: tilted(turns, 300, 1200, -800),
                crop: Some(CropRecipe {
                    size: 700,
                    offset_x: 300,
                    ..CropRecipe::default()
                }),
                lens,
                ..Look::default()
            };
            for (x, y) in [(0.0, 0.0), (10.25, 33.75), (150.0, 120.0)] {
                let (from_x, from_y) = look.source_point(x, y, 6000, 4000);
                let (back_x, back_y) = look.shown_point(from_x, from_y, 6000, 4000);
                assert!(
                    (back_x - x).abs() < 1e-6 && (back_y - y).abs() < 1e-6,
                    "{look:?} ({x}, {y}): ({back_x}, {back_y})"
                );
            }
        }
    }
}

#[test]
fn the_upright_point_is_the_source_point_without_the_lens_warp() {
    let plain = shaped(tilted(1, 0, 1000, 500));
    let bent = Look {
        lens: LensRecipe {
            distortion: 60,
            ..LensRecipe::default()
        },
        ..plain.clone()
    };
    let at = plain.source_point(20.0, 30.0, WIDTH, HEIGHT);

    assert_eq!(plain.upright_point(20.0, 30.0, WIDTH, HEIGHT), at);
    assert_eq!(bent.upright_point(20.0, 30.0, WIDTH, HEIGHT), at);
    assert_ne!(bent.source_point(20.0, 30.0, WIDTH, HEIGHT), at);
}

/// The full picture is large enough to be split between threads and the crop is not, so this also holds one thread to
/// what many draw.
#[test]
fn a_crop_with_turns_is_the_same_part_of_the_whole_picture() {
    let (width, height) = (2000, 1500);
    let source = filled(width, height, |x, y| {
        u8::try_from((x * 7 + y * 13) % 251).expect("a byte")
    });
    let lens = LensRecipe {
        distortion: 30,
        ca_blue: -40,
        ..LensRecipe::default()
    };
    for (turns, lens) in [(0, LensRecipe::default()), (1, LensRecipe::default()), (3, lens)] {
        let whole = Look {
            geometry: tilted(turns, 200, 600, -400),
            lens,
            ..Look::default()
        };
        let cropped = Look {
            crop: Some(CropRecipe {
                size: 500,
                offset_x: 400,
                offset_y: -300,
                ..CropRecipe::default()
            }),
            ..whole.clone()
        };
        let full = rendered(&source, &whole);
        let part = rendered(&source, &cropped);
        assert!(i64::from(full.width()) * i64::from(full.height()) >= 1 << 20);
        assert!(i64::from(part.width()) * i64::from(part.height()) < 1 << 20);

        let (x, y) = cropped.source_point(0.0, 0.0, width, height);
        let (left, top) = whole.shown_point(x, y, width, height);
        let (left, top) = (left.round() as i32, top.round() as i32);
        for y in 0..part.height() {
            let from = usize::try_from(left).expect("column") * 4;
            let row = part.get_row(y).expect("row");
            let same = &full.get_row(top + y).expect("row")[from..from + row.len()];
            assert_eq!(row, same, "turns {turns}, row {y}");
        }
    }
}

#[test]
fn a_spot_stays_on_what_it_removes() {
    let source = filled(WIDTH, HEIGHT, |x, y| {
        let (dx, dy) = (x - 100, y - 150);
        if dx * dx + dy * dy <= 64 { 0 } else { 128 }
    });
    let spot = Spot {
        mode: SpotMode::Clone,
        target: Point { x: 25_000, y: 50_000 },
        source: Point { x: 75_000, y: 30_000 },
        radius: 3_000,
        feather: 0,
        opacity: 100,
    };
    let geometry = tilted(1, 300, 1200, -800);
    let mut healed = Look::of(&EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots: vec![spot],
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    });
    healed.geometry = geometry;

    let marked = shaped(geometry);
    let (x, y) = marked.shown_point(100.0, 150.0, WIDTH, HEIGHT);
    assert!(pixel(&rendered(&source, &marked), x.round() as i32, y.round() as i32)[0] < 40);
    let picture = rendered(&source, &healed);
    for y in 0..picture.height() {
        for x in 0..picture.width() {
            assert_eq!(pixel(&picture, x, y)[0], 128, "({x}, {y})");
        }
    }
}

#[test]
fn a_masked_dot_stays_on_its_place_in_the_photo() {
    let mask = Arc::new(Mask {
        on: true,
        invert: false,
        shape: Shape::Radial {
            center: Point { x: 40_000, y: 45_000 },
            rx: 12_000,
            ry: 12_000,
            angle: 0,
            feather: 100,
        },
        range: None,
        tone: MaskTone {
            exposure: 100,
            ..MaskTone::default()
        },
    });
    let plain = Look::of(&EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: vec![mask],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    });
    let look = Look {
        geometry: tilted(0, 300, 1200, -800),
        ..plain.clone()
    };
    let source = flat();
    let upright = rendered(&source, &plain);
    let picture = rendered(&source, &look);

    let mut lit = 0;
    for y in 0..picture.height() {
        for x in 0..picture.width() {
            let (from_x, from_y) = nearest(look.source_point(f64::from(x), f64::from(y), WIDTH, HEIGHT));
            let (shown, expected) = (pixel(&picture, x, y)[0], pixel(&upright, from_x, from_y)[0]);
            assert!(shown.abs_diff(expected) <= 4, "({x}, {y}): {shown} for {expected}");
            lit += u32::from(shown > 140);
        }
    }
    assert!(lit > 100, "{lit}");
}

#[test]
fn grain_stays_on_its_place_in_the_photo() {
    let plain = Look {
        develop: DevelopTone {
            grain: Grain {
                amount: 100,
                seed: 7,
                ..Grain::default()
            },
            ..DevelopTone::default()
        },
        ..Look::default()
    };
    let look = Look {
        geometry: tilted(0, 300, 1200, -800),
        ..plain.clone()
    };
    let source = flat();
    let upright = rendered(&source, &plain);
    let picture = rendered(&source, &look);

    let mut checked = 0;
    for y in 0..picture.height() {
        for x in 0..picture.width() {
            let at = look.source_point(f64::from(x), f64::from(y), WIDTH, HEIGHT);
            // Only where the pixel lands nearly on one of the photo: the noise changes from pixel to pixel.
            if (at.0 - at.0.round()).abs() > 0.01 || (at.1 - at.1.round()).abs() > 0.01 {
                continue;
            }
            let (from_x, from_y) = nearest(at);
            let (shown, expected) = (pixel(&picture, x, y)[0], pixel(&upright, from_x, from_y)[0]);
            assert!(shown.abs_diff(expected) <= 3, "({x}, {y}): {shown} for {expected}");
            checked += 1;
        }
    }
    assert!(checked > 10, "{checked}");
}

/// The promise that no empty corner is left, for everything that shapes a picture at once: no pixel of the border of
/// the result comes from outside the photo (the renderer would repeat the edge there).
#[test]
fn no_border_pixel_of_a_cropped_turned_and_lens_corrected_perspective_comes_from_outside_the_photo() {
    let crop = CropRecipe {
        ratio_width: 1,
        ratio_height: 1,
        size: 1000,
        offset_x: 1000,
        offset_y: -1000,
    };
    for (vertical, horizontal) in [(2500, -2500), (-1200, 0), (0, 800)] {
        for (turns, straighten, distortion) in [(0, 0, 0), (1, 1500, 100), (2, -700, -100), (3, 250, 60)] {
            for (cropped, offset) in [(None, 100), (Some(crop), -100), (Some(crop), 0)] {
                let mut geometry = tilted(turns, straighten, vertical, horizontal);
                geometry.perspective.offset_x = offset;
                geometry.perspective.offset_y = -offset;
                let look = Look {
                    crop: cropped,
                    lens: LensRecipe {
                        distortion,
                        ..LensRecipe::default()
                    },
                    ..shaped(geometry)
                };
                let (across, down) = look.size(WIDTH, HEIGHT);
                let map = look.point_map(WIDTH, HEIGHT);
                let top_and_bottom = (0..across).flat_map(|x| [(x, 0), (x, down - 1)]);
                let sides = (0..down).flat_map(|y| [(0, y), (across - 1, y)]);
                for (x, y) in top_and_bottom.chain(sides) {
                    let (from_x, from_y) = map.source(f64::from(x), f64::from(y));
                    // Half a pixel past a centre is still inside the photo.
                    let inside = |at: f64, length: i32| (-0.51..=f64::from(length) - 0.49).contains(&at);
                    assert!(
                        inside(from_x, WIDTH) && inside(from_y, HEIGHT),
                        "{geometry:?} {distortion} ({x}, {y}): ({from_x}, {from_y})"
                    );
                }
            }
        }
    }
}
