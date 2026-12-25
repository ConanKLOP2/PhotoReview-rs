//! Composing, seam and trim of a panorama (`pr_imaging::merge`, Rust-only) on synthetic pictures. The expected numbers
//! repeat the integer steps of the seam and of the blend in Python.

use pr_core::sync::CancelToken;
use pr_imaging::merge::align::PointPair;
use pr_imaging::merge::compose::{
    ComposeError, Composed, Composer, canvas_bounds, canvas_size, full_canvas_size, largest_rectangle, trim_area,
};
use pr_imaging::merge::pano_geometry::{Link, PanoLayout, arrange_links, from_cylinder, to_cylinder};
use pr_imaging::merge::seam::find_seam;
use pr_imaging::merge::warp::CoveredArea;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// So long that the cylinder is flat: a photo shifted by whole pixels lands on whole pixels.
const FLAT: f64 = 1e9;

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

/// Two 200 x 100 photos, the second `offset` canvas pixels right of and below the first.
fn pair(offset: (f64, f64)) -> PanoLayout {
    let (width, height) = (200_usize, 100_usize);
    let (cx, cy) = (99.5, 49.5);
    let mut pairs = Vec::new();
    for gy in 0..9 {
        for gx in 0..13 {
            let from = (f64::from(gx) * 199.0 / 12.0, f64::from(gy) * 99.0 / 8.0);
            let (x, y) = to_cylinder(FLAT, from.0 - cx, from.1 - cy);
            let (x, y) = from_cylinder(FLAT, x - offset.0, y - offset.1).unwrap();
            let to = (x + cx, y + cy);
            if to.0 >= 0.0 && to.1 >= 0.0 && to.0 <= 2.0 * cx && to.1 <= 2.0 * cy {
                pairs.push(PointPair { from, to });
            }
        }
    }
    let link = Link {
        first: 0,
        second: 1,
        pairs,
    };
    arrange_links(&["a", "b"], &[(width, height); 2], &[link], Some(FLAT)).unwrap()
}

fn join(layout: &PanoLayout, photos: [&PixelBuffer; 2], canvas: Option<PixelBuffer>) -> Composed {
    let gains = [1.0, 1.0];
    let mut composer = match canvas {
        Some(canvas) => Composer::with_canvas(layout, &gains, 1.0, canvas).unwrap(),
        None => Composer::new(layout, &gains, 1.0).unwrap(),
    };
    while let Some(photo) = composer.next_photo() {
        composer.add(photos[photo], &CancelToken::new()).unwrap();
    }
    composer.finish().unwrap()
}

/// The blue channel of the canvas pixel.
fn at(composed: &Composed, x: usize, y: usize) -> u8 {
    composed.pixels.get_row(y as i32).unwrap()[x * 4]
}

/// A repeatable pattern with edges.
fn pattern(x: usize, y: usize) -> u8 {
    ((x / 7 * 31 + y / 5 * 17) % 200 + (x * 13 + y * 7) % 32) as u8
}

#[test]
fn equal_pictures_give_the_same_picture() {
    let layout = pair((100.0, 0.0));
    assert_eq!(canvas_size(&layout, 1.0), Ok((300, 100)));
    assert!((canvas_bounds(&layout).left + 99.5).abs() < 1e-6);
    let left = picture(200, 100, pattern);
    let right = picture(200, 100, |x, y| pattern(x + 100, y));
    let composed = join(&layout, [&left, &right], None);
    let scene = picture(300, 100, pattern);
    assert_eq!(composed.pixels.bytes().unwrap(), scene.bytes().unwrap());
    // 38 x 13 cells, all covered, pulled in by one.
    let trimmed = CoveredArea {
        x: 8,
        y: 8,
        width: 288,
        height: 88,
    };
    assert_eq!(composed.trimmed, trimmed);
    let view = composed.trimmed_view().unwrap();
    assert_eq!((view.width, view.height, view.stride), (288, 88, 1200));
    assert_eq!(view.row(0).unwrap(), &scene.get_row(8).unwrap()[32..32 + 288 * 4]);
    assert_eq!(view.row(87).unwrap(), &scene.get_row(95).unwrap()[32..32 + 288 * 4]);
    assert_eq!(view.row(88), None);
}

#[test]
fn a_brighter_photo_is_blended_in_without_a_step_back() {
    let (dark, bright) = (picture(200, 100, |_, _| 50), picture(200, 100, |_, _| 200));
    let composed = join(&pair((100.0, 0.0)), [&dark, &bright], None);
    let row: Vec<u8> = (0..300).map(|x| at(&composed, x, 0)).collect();
    assert!(row.windows(2).all(|pair| pair[0] <= pair[1]), "{row:?}");
    let seen = [0, 100, 140, 149, 160, 199, 299].map(|x| row[x]);
    assert_eq!(seen, [50, 50, 90, 127, 171, 200, 200]);
    for y in 1..100 {
        assert!((0..300).all(|x| at(&composed, x, y) == row[x]), "row {y}");
    }
}

/// A block of 20 x 40 pixels on the middle line of the overlap, seen by the right photo only.
fn in_block(x: usize, y: usize) -> bool {
    (40..60).contains(&x) && (30..70).contains(&y)
}

#[test]
fn the_seam_goes_around_what_only_one_photo_shows() {
    let seam = find_seam(100, 100, |x, y| Some(if in_block(x, y) { 43_200 } else { 0 })).unwrap();
    // The middle of the overlap away from the block, just left of it beside the block.
    assert_eq!((seam[0], seam[99]), (49, 49));
    assert!(seam[30..70].iter().all(|&column| column == 39), "{seam:?}");
    assert!(seam.windows(2).all(|pair| pair[0].abs_diff(pair[1]) <= 1), "{seam:?}");
}

#[test]
fn the_seam_keeps_to_the_middle_of_the_overlap_of_each_row() {
    let seam = find_seam(9, 4, |x, _| (2..7).contains(&x).then_some(0)).unwrap();
    assert_eq!(seam, [4, 4, 4, 4]);
    assert_eq!(find_seam(0, 2, |_, _| None).unwrap(), [0, 0]);
}

#[test]
fn a_block_in_one_photo_stays_whole() {
    let plain = picture(200, 100, |_, _| 100);
    let marked = picture(200, 100, |x, y| if in_block(x, y) { 220 } else { 100 });
    let composed = join(&pair((100.0, 0.0)), [&plain, &marked], None);
    // A cut through the block would leave a half of it at 100.
    for y in 30..70 {
        for x in 140..160 {
            assert!(at(&composed, x, y) >= 202, "{x} {y}: {}", at(&composed, x, y));
        }
    }
    for y in 0..100 {
        for x in (0..300).filter(|&x| !(140..160).contains(&x) || !(30..70).contains(&y)) {
            assert!(at(&composed, x, y) <= 132, "{x} {y}: {}", at(&composed, x, y));
        }
    }
}

#[test]
fn every_pixel_of_a_used_canvas_is_written_and_empty_places_are_trimmed() {
    let layout = pair((30.0, 40.0));
    let mut canvas = PixelBuffer::allocate(230, 140, PixelLayout::Bgr32).unwrap();
    canvas.bytes_mut().unwrap().fill(0xCD);
    let grey = picture(200, 100, |_, _| 100);
    let composed = join(&layout, [&grey, &grey], Some(canvas));
    for y in 0..140 {
        let row = composed.pixels.get_row(y as i32).unwrap();
        for (x, pixel) in row.chunks_exact(4).enumerate() {
            let covered = (x < 200 && y < 100) || (x >= 30 && y >= 40);
            let value = if covered { 100 } else { 0 };
            assert_eq!(pixel, [value, value, value, 255], "{x} {y}");
        }
    }
    let trimmed = CoveredArea {
        x: 40,
        y: 8,
        width: 152,
        height: 128,
    };
    assert_eq!(composed.trimmed, trimmed);
}

/// A mask from rows of `#` (covered) and `.`.
fn mask(rows: &[&str]) -> Vec<bool> {
    rows.iter()
        .flat_map(|row| row.chars().map(|cell| cell == '#'))
        .collect()
}

#[test]
fn trim_of_an_l_shaped_mask() {
    let cells = mask(&["####....", "####....", "####....", "####....", "########", "########"]);
    let arm = CoveredArea {
        x: 0,
        y: 0,
        width: 4,
        height: 6,
    };
    assert_eq!(largest_rectangle(&cells, 8, 6), Ok(Some(arm)));
    let inner = CoveredArea {
        x: 1,
        y: 1,
        width: 2,
        height: 4,
    };
    assert_eq!(trim_area(&cells, 8, 6), Ok(Some(inner)));
}

#[test]
fn a_rectangle_too_thin_to_pull_in_is_kept() {
    let cells = mask(&["....", "####", "####", "...."]);
    let strip = CoveredArea {
        x: 0,
        y: 1,
        width: 4,
        height: 2,
    };
    assert_eq!(trim_area(&cells, 4, 4), Ok(Some(strip)));
    assert_eq!(largest_rectangle(&[false; 6], 3, 2), Ok(None));
    assert_eq!(largest_rectangle(&[true; 6], 4, 2), Err(ComposeError::Mismatch));
}

#[test]
fn a_reduced_canvas_takes_reduced_photos() {
    let layout = pair((100.0, 0.0));
    assert_eq!(canvas_size(&layout, 0.5), Ok((150, 50)));
    // Slopes, so that sampling at the wrong place gives another value. Pixel `i` of a half picture lies at layout pixel
    // 2i + 0.5, so canvas pixel (c, r) samples at (c - 0.25, r - 0.25) of the left one.
    let ramp = |from: usize| picture(100, 50, move |x, y| u8::try_from(from + x + 2 * y).unwrap());
    let (left, right) = (ramp(0), ramp(50));
    let gains = [1.0, 1.0];
    let mut composer = Composer::new(&layout, &gains, 0.5).unwrap();
    composer.add(&left, &CancelToken::new()).unwrap();
    composer.add(&right, &CancelToken::new()).unwrap();
    let composed = composer.finish().unwrap();
    for y in [10, 30] {
        for x in [10, 30, 60, 75, 90, 110, 140] {
            assert_eq!(usize::from(at(&composed, x, y)), x + 2 * y - 1, "{x} {y}");
        }
    }
}

#[test]
fn a_right_to_left_row_is_joined_in_canvas_order_with_the_gain_of_each_photo() {
    let layout = pair((-100.0, 0.0));
    assert_eq!(layout.order(), [1, 0]);
    let photos = [picture(200, 100, |_, _| 100), picture(200, 100, |_, _| 60)];
    let gains = [1.0, 2.0];
    let mut composer = Composer::new(&layout, &gains, 1.0).unwrap();
    for expected in [1, 0] {
        assert_eq!(composer.next_photo(), Some(expected));
        composer.add(&photos[expected], &CancelToken::new()).unwrap();
    }
    assert_eq!(composer.next_photo(), None);
    let composed = composer.finish().unwrap();
    // Photo 1 on the left, 60 doubled in linear light; photo 0 on the right as it is.
    let seen = [0, 50, 149, 250, 299].map(|x| at(&composed, x, 50));
    assert_eq!(seen, [85, 85, 93, 100, 100]);
}

#[test]
fn no_step_shows_where_the_blend_ends_on_one_photo() {
    // Far enough apart from top to bottom that the blend region ends inside each photo.
    let layout = pair((70.0, 80.0));
    assert_eq!(canvas_size(&layout, 1.0), Ok((270, 180)));
    let (dark, bright) = (picture(200, 100, |_, _| 100), picture(200, 100, |_, _| 160));
    let composed = join(&layout, [&dark, &bright], None);
    // The region is rows 16..164: untouched above and below it, fading in from its sides.
    for x in 70..200 {
        assert_eq!([at(&composed, x, 15), at(&composed, x, 16)], [100, 100], "{x}");
        assert_eq!([at(&composed, x, 163), at(&composed, x, 164)], [160, 160], "{x}");
    }
    for (x, rows) in [(199, 0..80), (70, 100..180)] {
        let column: Vec<u8> = rows.map(|y| at(&composed, x, y)).collect();
        assert!(
            column.windows(2).all(|pair| pair[0].abs_diff(pair[1]) <= 2),
            "{column:?}"
        );
    }
    assert_eq!([at(&composed, 199, 64), at(&composed, 70, 120)], [124, 139]);
}

#[test]
fn a_turned_camera_with_a_short_focal_length_gives_the_scene_back() {
    const FOCAL: f64 = 250.0;
    let (width, height) = (200_usize, 150_usize);
    let (cx, cy) = (99.5, 74.5);
    // The second photo is turned by 0.08 radians and lies to the right and below.
    let (sin, cos) = 0.08_f64.sin_cos();
    let mut pairs = Vec::new();
    for gy in 0..11 {
        for gx in 0..13 {
            let from = (f64::from(gx) * 199.0 / 12.0, f64::from(gy) * 149.0 / 10.0);
            let (x, y) = to_cylinder(FOCAL, from.0 - cx, from.1 - cy);
            let (x, y) = from_cylinder(FOCAL, cos * x - sin * y - 110.0, sin * x + cos * y - 25.0).unwrap();
            let to = (x + cx, y + cy);
            if to.0 >= 0.0 && to.1 >= 0.0 && to.0 <= 2.0 * cx && to.1 <= 2.0 * cy {
                pairs.push(PointPair { from, to });
            }
        }
    }
    let link = Link {
        first: 0,
        second: 1,
        pairs,
    };
    let layout = arrange_links(&["a", "b"], &[(width, height); 2], &[link], Some(FOCAL)).unwrap();
    let scene = |x: f64, y: f64| 128.0 + 50.0 * (x / 30.0).sin() + 50.0 * (y / 20.0).sin();
    let photos = [0, 1].map(|photo| {
        picture(width, height, |u, v| {
            let (x, y) = layout.to_canvas(photo, u as f64, v as f64).unwrap();
            scene(x, y).round() as u8
        })
    });
    let composed = join(&layout, [&photos[0], &photos[1]], None);
    let bounds = canvas_bounds(&layout);
    let mut checked = 0;
    for row in 0..composed.pixels.height() as usize {
        for column in 0..composed.pixels.width() as usize {
            let (x, y) = (bounds.left + column as f64, bounds.top + row as f64);
            let covered = (0..2).any(|photo| {
                layout.to_frame(photo, x, y).is_some_and(|(u, v)| {
                    (0.01..=2.0 * cx - 0.01).contains(&u) && (0.01..=2.0 * cy - 0.01).contains(&v)
                })
            });
            if covered {
                checked += 1;
                let value = f64::from(at(&composed, column, row));
                assert!((value - scene(x, y)).abs() <= 3.0, "{column} {row}: {value}");
            }
        }
    }
    assert!(checked > 40_000, "{checked}");
}

#[test]
fn a_gain_brightens_in_linear_light() {
    let layout = pair((100.0, 0.0));
    let grey = picture(200, 100, |_, _| 100);
    let gains = [2.0, 2.0];
    let mut composer = Composer::new(&layout, &gains, 1.0).unwrap();
    composer.add(&grey, &CancelToken::new()).unwrap();
    composer.add(&grey, &CancelToken::new()).unwrap();
    let composed = composer.finish().unwrap();
    assert!((0..300).all(|x| at(&composed, x, 50) == 138));
}

#[test]
fn wrong_inputs_and_a_cancel_are_errors() {
    let layout = pair((100.0, 0.0));
    let gains = [1.0, 1.0];
    let grey = picture(200, 100, |_, _| 100);
    let mismatch = Some(ComposeError::Mismatch);
    assert_eq!(Composer::new(&layout, &gains[..1], 1.0).err(), mismatch);
    assert_eq!(Composer::new(&layout, &gains, 0.0).err(), mismatch);
    let small = PixelBuffer::allocate(10, 10, PixelLayout::Bgr32).unwrap();
    assert_eq!(Composer::with_canvas(&layout, &gains, 1.0, small).err(), mismatch);
    assert_eq!(canvas_size(&layout, 1000.0), Err(ComposeError::TooLarge));
    // The plan reduces a canvas that cannot be written, so its size is still told.
    assert_eq!(canvas_size(&layout, 250.0), Err(ComposeError::TooLarge));
    assert_eq!(full_canvas_size(&layout, 250.0), Ok((74_751, 24_751)));
    assert_eq!(full_canvas_size(&layout, 0.0), Err(ComposeError::Mismatch));

    let mut composer = Composer::new(&layout, &gains, 1.0).unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(composer.add(&grey, &cancel), Err(ComposeError::Canceled));
    composer.add(&grey, &CancelToken::new()).unwrap();
    assert_eq!(composer.finish().err(), mismatch);
}
