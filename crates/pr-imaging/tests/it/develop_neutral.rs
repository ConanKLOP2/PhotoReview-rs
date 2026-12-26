//! The neutral point of the white balance (Rust-only): known colours, clipped and dark spots, and the spot under a
//! position of a cropped, turned and straightened picture.

use pr_imaging::develop::neutral::{NeutralError, WhiteBalance, neutral_balance, pick_white_balance};
use pr_imaging::develop::render::render_look;
use pr_imaging::develop::{CropRecipe, Geometry, Look, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// A picture of the colour `rgb(x, y)`.
fn picture(width: i32, height: i32, rgb: impl Fn(i32, i32) -> [u8; 3]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, pixel) in (0..width).zip(row.chunks_exact_mut(4)) {
            let [red, green, blue] = rgb(x, y);
            pixel.copy_from_slice(&[blue, green, red, 255]);
        }
    }
    buffer
}

fn flat(rgb: [u8; 3]) -> PixelBuffer {
    picture(9, 9, |_, _| rgb)
}

fn balance(temperature: i32, tint: i32) -> WhiteBalance {
    WhiteBalance { temperature, tint }
}

fn pick_middle(buffer: &PixelBuffer) -> Result<WhiteBalance, NeutralError> {
    pick_white_balance(buffer, (4.0, 4.0), (9, 9))
}

#[test]
fn the_sliders_make_a_known_colour_grey() {
    // Linear light, blue first.
    let colour = [0.15, 0.18, 0.20];
    let found = neutral_balance(colour);
    assert_eq!(found, balance(-42, 19));

    let warm = f64::from(found.temperature) / 100.0 * 0.5;
    let magenta = f64::from(found.tint) / 100.0 * 0.3;
    let [blue, green, red] = colour;
    let out = [blue * (-warm).exp2(), green * (-magenta).exp2(), red * warm.exp2()];
    let low = out.into_iter().fold(f64::MAX, f64::min);
    let high = out.into_iter().fold(0.0, f64::max);
    assert!((high - low) / low < 0.005, "{out:?}");

    assert_eq!(neutral_balance([0.20, 0.18, 0.15]), balance(42, 19));
    assert_eq!(neutral_balance([0.2, 0.2, 0.2]), balance(0, 0));
}

#[test]
fn the_picked_balance_renders_the_spot_grey() {
    let source = flat([124, 118, 108]);
    let found = pick_middle(&source).expect("a grey");
    assert_eq!(found, balance(-43, 20));

    let look = Look {
        tone: ToneRecipe {
            temperature: found.temperature,
            tint: found.tint,
            ..ToneRecipe::default()
        },
        ..Look::default()
    };
    let shown = render_look(&source, &look).expect("render").expect("a new picture");
    let pixel = &shown.get_row(4).expect("row")[..3];
    let (low, high) = (pixel.iter().min(), pixel.iter().max());
    assert!(high.zip(low).is_some_and(|(high, low)| high - low <= 1), "{pixel:?}");
}

#[test]
fn a_result_beyond_the_sliders_is_clamped() {
    assert_eq!(neutral_balance([1.0, 0.5, 0.01]), balance(100, 100));
    assert_eq!(pick_middle(&flat([200, 40, 40])), Ok(balance(-100, -100)));
}

#[test]
fn the_square_is_averaged_in_linear_light() {
    let checker = picture(9, 9, |x, y| [if (x + y) % 2 == 0 { 180 } else { 60 }, 120, 120]);
    // An average of the stored values would give (-6, -10).
    assert_eq!(pick_middle(&checker), Ok(balance(-46, -77)));
}

#[test]
fn only_the_five_by_five_square_counts() {
    let spot = picture(9, 9, |x, y| {
        if (2..=6).contains(&x) && (2..=6).contains(&y) {
            [124, 118, 108]
        } else {
            [255, 0, 0]
        }
    });
    assert_eq!(pick_middle(&spot), Ok(balance(-43, 20)));
    assert_eq!(
        pick_white_balance(&spot, (5.0, 4.0), (9, 9)),
        Err(NeutralError::Clipped)
    );
}

#[test]
fn a_clipped_or_nearly_black_spot_is_refused() {
    for clipped in [[255, 128, 128], [128, 254, 128], [128, 128, 255]] {
        assert_eq!(pick_middle(&flat(clipped)), Err(NeutralError::Clipped), "{clipped:?}");
    }
    assert!(pick_middle(&flat([253, 253, 253])).is_ok());
    for dark in [[0, 0, 0], [7, 40, 40], [40, 40, 7]] {
        assert_eq!(pick_middle(&flat(dark)), Err(NeutralError::TooDark), "{dark:?}");
    }
    assert_eq!(pick_middle(&flat([8, 8, 8])), Ok(balance(0, 0)));
}

#[test]
fn a_transparent_spot_has_nothing_to_read() {
    let mut clear = PixelBuffer::allocate(9, 9, PixelLayout::Pbgra32).expect("allocate");
    clear.bytes_mut().expect("bytes").fill(0);
    assert_eq!(pick_middle(&clear), Err(NeutralError::Unreadable));
}

#[test]
fn a_position_is_scaled_to_the_base_and_one_off_the_photo_is_refused() {
    let halves = picture(40, 20, |x, _| if x < 20 { [128, 128, 128] } else { [124, 118, 108] });
    let photo = (80, 40);
    assert_eq!(pick_white_balance(&halves, (20.0, 20.0), photo), Ok(balance(0, 0)));
    assert_eq!(pick_white_balance(&halves, (60.0, 20.0), photo), Ok(balance(-43, 20)));
    // The corners have a part of the square only.
    assert_eq!(pick_white_balance(&halves, (-0.5, -0.5), photo), Ok(balance(0, 0)));
    assert_eq!(pick_white_balance(&halves, (79.0, 39.0), photo), Ok(balance(-43, 20)));
    for outside in [(-1.0, 0.0), (79.5, 0.0), (0.0, 39.5), (f64::NAN, 0.0)] {
        assert_eq!(
            pick_white_balance(&halves, outside, photo),
            Err(NeutralError::Outside),
            "{outside:?}"
        );
    }
}

#[test]
fn a_position_of_a_cropped_turned_and_straightened_picture_reads_the_spot_shown_there() {
    let (width, height) = (160, 120);
    let colours = [[124, 118, 108], [108, 118, 124], [118, 124, 108], [128, 128, 128]];
    let source = picture(width, height, |x, y| {
        colours[usize::from(x >= width / 2) + 2 * usize::from(y >= height / 2)]
    });
    let crop = CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 700,
        offset_x: 1000,
        offset_y: -500,
    };
    let mut seen = Vec::new();
    for straighten in [0, 700] {
        for turns in 0..4 {
            for crop in [None, Some(crop)] {
                let look = Look {
                    geometry: Geometry {
                        turns,
                        straighten,
                        ..Geometry::default()
                    },
                    crop,
                    ..Look::default()
                };
                let rendered = render_look(&source, &look).expect("render");
                let shown = rendered.as_ref().unwrap_or(&source);
                let size = (shown.width(), shown.height());
                let mut spots = 0;
                for y in (4..size.1 - 4).step_by(5) {
                    for x in (4..size.0 - 4).step_by(5) {
                        if !is_flat(shown, x, y) {
                            continue;
                        }
                        let at = (f64::from(x), f64::from(y));
                        let expected = pick_white_balance(shown, at, size).expect("a spot");
                        let from = look.source_point(at.0, at.1, width, height);
                        assert_eq!(
                            pick_white_balance(&source, from, (width, height)),
                            Ok(expected),
                            "{look:?} at {at:?}"
                        );
                        if !seen.contains(&expected) {
                            seen.push(expected);
                        }
                        spots += 1;
                    }
                }
                assert!(spots > 0, "{look:?}");
            }
        }
    }
    assert_eq!(seen.len(), colours.len());
}

/// The pixels up to 4 away from `(x, y)` have its colour.
fn is_flat(buffer: &PixelBuffer, x: i32, y: i32) -> bool {
    let pixel = |x: i32, y: i32| {
        let at = usize::try_from(x).expect("a column") * 4;
        buffer.get_row(y).expect("row")[at..at + 3].to_vec()
    };
    let middle = pixel(x, y);
    (y - 4..=y + 4).all(|other_y| (x - 4..=x + 4).all(|other_x| pixel(other_x, other_y) == middle))
}
