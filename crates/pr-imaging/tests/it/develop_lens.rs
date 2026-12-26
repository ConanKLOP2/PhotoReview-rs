//! Manual lens correction (Rust-only): corner light, distortion, colour edges and purple fringe.

use std::sync::Arc;

use pr_core::edit::recipe::EditRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::develop::render::{render_look, render_look_owned};
use pr_imaging::develop::{
    CropRecipe, Detail, DevelopTone, Geometry, LensRecipe, Look, RenderScale, ToneRecipe, Vignette,
};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn image(width: i32, height: i32, pixel: impl Fn(i32, i32) -> [u8; 3]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, to) in (0..width).zip(row.chunks_exact_mut(4)) {
            let [blue, green, red] = pixel(x, y);
            to.copy_from_slice(&[blue, green, red, 255]);
        }
    }
    buffer
}

fn at(buffer: &PixelBuffer, x: i32, y: i32) -> [u8; 3] {
    let row = buffer.get_row(y).expect("row");
    let start = usize::try_from(x).expect("column") * 4;
    [row[start], row[start + 1], row[start + 2]]
}

fn with(lens: LensRecipe) -> Look {
    Look {
        lens,
        ..Look::default()
    }
}

fn light(falloff: i8, falloff_mid: i8) -> Look {
    with(LensRecipe {
        falloff,
        falloff_mid,
        ..LensRecipe::default()
    })
}

fn bend(distortion: i8) -> Look {
    with(LensRecipe {
        distortion,
        ..LensRecipe::default()
    })
}

fn rendered(src: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(src, look).expect("render").expect("a new picture")
}

fn assert_near(actual: u8, expected: u8, levels: u8) {
    assert!(actual.abs_diff(expected) <= levels, "{actual} for {expected}");
}

#[test]
fn corner_light_grows_with_the_distance_from_the_middle() {
    // Half the diagonal is 500.7 px, so (450, 600) lies at r = 0.499.
    let source = image(601, 801, |_, _| [100; 3]);

    let shown = rendered(&source, &light(100, 0));

    assert_near(at(&shown, 300, 400)[1], 100, 1);
    assert_near(at(&shown, 450, 600)[1], 106, 1);
    assert_near(at(&shown, 150, 200)[1], 106, 1);
    for (x, y) in [(0, 0), (600, 0), (0, 800), (600, 800)] {
        assert_near(at(&shown, x, y)[1], 162, 1);
    }
}

#[test]
fn the_midpoint_moves_where_the_light_changes_and_a_negative_value_darkens() {
    let source = image(601, 801, |_, _| [100; 3]);

    assert_near(at(&rendered(&source, &light(100, 50)), 450, 600)[0], 102, 1);
    assert_near(at(&rendered(&source, &light(100, -50)), 450, 600)[0], 128, 1);
    assert_near(at(&rendered(&source, &light(-100, 0)), 0, 0)[2], 60, 1);
}

#[test]
fn a_negative_exposure_still_finds_what_the_corner_light_lifted_over_white() {
    let source = image(601, 801, |_, _| [200; 3]);
    let look = Look {
        tone: ToneRecipe {
            exposure: -100,
            ..ToneRecipe::default()
        },
        ..light(100, 0)
    };

    assert_eq!(at(&rendered(&source, &light(100, 0)), 0, 0), [255; 3]);
    let shown = rendered(&source, &look);

    assert_near(at(&shown, 0, 0)[0], 233, 1);
    assert_near(at(&shown, 300, 400)[0], 146, 1);
}

#[test]
fn crop_and_turn_keep_the_corner_light_of_the_whole_photo() {
    let source = image(97, 65, |x, y| {
        let value = u8::try_from((x * 7 + y * 13) % 256).expect("level");
        [value, value / 2, 255 - value]
    });
    let shape = Look {
        crop: Some(CropRecipe {
            size: 600,
            offset_x: 700,
            offset_y: -300,
            ..CropRecipe::default()
        }),
        geometry: Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        },
        ..Look::default()
    };
    let lit = rendered(&source, &light(80, 10));

    let expected = rendered(&lit, &shape);
    let actual = rendered(
        &source,
        &Look {
            lens: light(80, 10).lens,
            ..shape
        },
    );

    assert!(actual.bytes().expect("bytes") == expected.bytes().expect("bytes"));
}

#[test]
fn noise_is_reduced_before_the_corner_light() {
    let source = image(97, 65, |x, y| [if (x + y) % 2 == 0 { 96 } else { 104 }; 3]);
    let quiet = Look {
        develop: DevelopTone {
            detail: Detail {
                noise_luminance: 80,
                ..Detail::default()
            },
            ..DevelopTone::default()
        },
        ..Look::default()
    };
    let denoised = rendered(&source, &quiet);

    let expected = rendered(&denoised, &light(100, 0));
    let actual = rendered(
        &source,
        &Look {
            lens: light(100, 0).lens,
            ..quiet
        },
    );

    assert!(denoised.bytes().expect("bytes") != source.bytes().expect("bytes"));
    assert!(actual.bytes().expect("bytes") == expected.bytes().expect("bytes"));
}

#[test]
fn a_bent_picture_takes_the_corner_light_of_the_captured_place() {
    let source = image(601, 801, |_, _| [100; 3]);
    let shown = |distortion| {
        let mut look = light(100, 0);
        look.lens.distortion = distortion;
        rendered(&source, &look)
    };

    // Unbent, these places have 162, 128 and 120.
    let barrel = shown(100);
    assert_near(at(&barrel, 0, 0)[1], 140, 1);
    assert_near(at(&barrel, 300, 0)[1], 124, 1);
    assert_near(at(&barrel, 100, 100)[1], 118, 1);
    let pincushion = shown(-100);
    assert_near(at(&pincushion, 300, 0)[1], 125, 1);
    assert_near(at(&pincushion, 100, 100)[1], 117, 1);
}

#[test]
fn a_vignette_that_waits_for_the_defringe_is_applied_once() {
    let source = image(64, 48, |_, _| [100; 3]);
    let vignetted = Look {
        develop: DevelopTone {
            vignette: Vignette {
                amount: -60,
                ..Vignette::default()
            },
            ..DevelopTone::default()
        },
        ..Look::default()
    };
    let defringed = Look {
        lens: LensRecipe {
            defringe: 100,
            ..LensRecipe::default()
        },
        ..vignetted.clone()
    };
    let expected = rendered(&source, &vignetted);
    assert_ne!(at(&expected, 0, 0), [100; 3]);

    let screen = rendered(&source, &defringed);
    let exported =
        render_look_owned(Arc::new(source), &defringed, RenderScale::FULL, &CancelToken::none()).expect("render");

    assert!(screen.bytes().expect("bytes") == expected.bytes().expect("bytes"));
    assert!(exported.bytes().expect("bytes") == expected.bytes().expect("bytes"));
}

#[test]
fn neutral_lens_values_change_nothing() {
    let source = image(9, 7, |_, _| [30, 90, 200]);
    // The midpoint alone says nothing.
    let recipe = EditRecipe {
        lens: LensRecipe {
            falloff_mid: 30,
            ..LensRecipe::default()
        },
        ..EditRecipe::default()
    };

    assert!(recipe.is_neutral());
    assert!(Look::of(&recipe).is_neutral());
    assert!(render_look(&source, &Look::of(&recipe)).expect("render").is_none());
}

#[test]
fn a_recipe_with_only_a_lens_value_is_rendered_with_it() {
    let source = image(64, 48, |_, _| [100; 3]);
    let recipe = EditRecipe {
        lens: light(100, 0).lens,
        ..EditRecipe::default()
    };

    let look = Look::of(&recipe);

    assert!(!look.reshapes());
    assert!(
        Look::of(&EditRecipe {
            lens: bend(10).lens,
            ..EditRecipe::default()
        })
        .reshapes()
    );
    let exported = render_look_owned(Arc::new(source), &look, RenderScale::FULL, &CancelToken::none()).expect("render");
    assert!(at(&exported, 0, 0)[0] > 150);
}

#[test]
fn screen_and_export_give_the_same_bytes_with_every_lens_value() {
    let lens = LensRecipe {
        distortion: 40,
        ca_red: 60,
        ca_blue: -60,
        falloff: 50,
        falloff_mid: 5,
        defringe: 100,
        database: 0,
    };
    let painted_only = LensRecipe {
        falloff: 50,
        defringe: 100,
        ..LensRecipe::default()
    };
    // Above the size that is split between threads.
    let textured = || {
        image(1200, 901, |x, y| {
            if (x / 9 + y / 11) % 2 == 0 {
                [240, 240, 240]
            } else {
                [200, 60, 180]
            }
        })
    };
    for look in [with(lens), with(painted_only)] {
        let screen = rendered(&textured(), &look);
        let exported =
            render_look_owned(Arc::new(textured()), &look, RenderScale::FULL, &CancelToken::none()).expect("render");

        assert!(screen.bytes().expect("bytes") == exported.bytes().expect("bytes"));
    }
}

#[test]
fn the_middle_stays_and_the_frame_stays_filled_when_distortion_is_corrected() {
    let (width, height) = (3000, 2000);
    let (middle_x, middle_y) = (1499.5, 999.5);
    let barrel = bend(100);
    let near = |actual: (f64, f64), expected: (f64, f64)| {
        assert!(
            (actual.0 - expected.0).abs() < 1e-3 && (actual.1 - expected.1).abs() < 1e-3,
            "{actual:?} for {expected:?}"
        );
    };

    near(
        barrel.source_point(middle_x, middle_y, width, height),
        (middle_x, middle_y),
    );
    // The middle of a long side lands on the border; the corner reads from r = 0.878389.
    near(barrel.source_point(middle_x, -0.5, width, height), (middle_x, -0.5));
    let share = 0.878_389;
    near(
        barrel.source_point(-0.5, -0.5, width, height),
        (middle_x - 1500.0 * share, middle_y - 1000.0 * share),
    );
    // The other way round the corner lands on the corner.
    near(bend(-100).source_point(-0.5, -0.5, width, height), (-0.5, -0.5));
}

#[test]
fn no_extreme_of_the_lens_values_reads_beyond_the_photo() {
    for (width, height) in [(3000, 2000), (2000, 3000), (1000, 1000), (4000, 250)] {
        let (w, h) = (f64::from(width), f64::from(height));
        let (cx, cy) = ((w - 1.0) / 2.0, (h - 1.0) / 2.0);
        for distortion in [-100, -30, 0, 30, 100] {
            for (ca_red, ca_blue) in [(-100, -100), (-100, 100), (100, -100), (100, 100)] {
                let look = with(LensRecipe {
                    distortion,
                    ca_red,
                    ca_blue,
                    ..LensRecipe::default()
                });
                for step in 0..=40 {
                    let along = f64::from(step) / 40.0;
                    let (x, y) = (along * w - 0.5, along * h - 0.5);
                    for shown in [(x, -0.5), (x, h - 0.5), (-0.5, y), (w - 0.5, y)] {
                        let green = look.source_point(shown.0, shown.1, width, height);
                        for edge in [0, ca_red, ca_blue] {
                            let share = 1.0 + 0.002 * f64::from(edge) / 100.0;
                            let (sx, sy) = (cx + (green.0 - cx) * share, cy + (green.1 - cy) * share);
                            assert!(
                                (-0.501..=w - 0.499).contains(&sx) && (-0.501..=h - 0.499).contains(&sy),
                                "{width}x{height} {distortion} {edge}: {shown:?} reads ({sx}, {sy})"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_bent_picture_shows_the_pixels_its_source_points_name() {
    let (width, height) = (61, 43);
    let step = |value: i32| u8::try_from(value * 4).expect("level");
    let source = image(width, height, |x, y| [step(x), step(y), 0]);
    let crop = CropRecipe {
        size: 700,
        offset_x: 500,
        ..CropRecipe::default()
    };
    for distortion in [-100, 100] {
        for (turns, straighten, crop) in [(0, 0, None), (1, 300, None), (3, -700, Some(crop))] {
            let look = Look {
                geometry: Geometry {
                    turns,
                    straighten,
                    ..Geometry::default()
                },
                crop,
                ..bend(distortion)
            };
            let shown = rendered(&source, &look);
            assert_eq!((shown.width(), shown.height()), look.size(width, height));
            let mut checked = 0;
            for y in 0..shown.height() {
                for x in 0..shown.width() {
                    let (sx, sy) = look.source_point(f64::from(x), f64::from(y), width, height);
                    let back = look.shown_point(sx, sy, width, height);
                    assert!(
                        (back.0 - f64::from(x)).abs() < 1e-3 && (back.1 - f64::from(y)).abs() < 1e-3,
                        "{back:?} for ({x}, {y})"
                    );
                    // All four taps of the cubic lie inside the photo, where it follows a ramp exactly.
                    if sx < 2.0 || sy < 2.0 || sx > f64::from(width) - 3.0 || sy > f64::from(height) - 3.0 {
                        continue;
                    }
                    let [blue, green, _] = at(&shown, x, y);
                    assert!(
                        (f64::from(blue) - 4.0 * sx).abs() <= 1.0 && (f64::from(green) - 4.0 * sy).abs() <= 1.0,
                        "{distortion} {turns} {straighten} ({x}, {y}): {blue} {green} for ({sx}, {sy})"
                    );
                    checked += 1;
                }
            }
            assert!(checked > 200, "{checked}");
        }
    }
}

#[test]
fn a_uniform_picture_stays_uniform_for_every_lens_value() {
    for (width, height) in [(40, 30), (1, 1), (1, 17), (23, 1)] {
        let source = image(width, height, |_, _| [90, 140, 200]);
        for distortion in [-100, 0, 100] {
            for edge in [-100, 100] {
                for straighten in [0, 700] {
                    let look = Look {
                        geometry: Geometry {
                            turns: 0,
                            straighten,
                            ..Geometry::default()
                        },
                        ..with(LensRecipe {
                            distortion,
                            ca_red: edge,
                            ca_blue: -edge,
                            ..LensRecipe::default()
                        })
                    };

                    let shown = rendered(&source, &look);

                    assert_eq!((shown.width(), shown.height()), look.size(width, height));
                    let bytes = shown.bytes().expect("bytes");
                    assert!(
                        bytes.chunks_exact(4).all(|pixel| pixel == [90, 140, 200, 255]),
                        "{width}x{height} {distortion} {edge} {straighten}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_crop_of_a_bent_picture_keeps_its_bytes() {
    let source = image(211, 143, |x, y| {
        let value = u8::try_from((x * 5 + y * 11) % 256).expect("level");
        [value, 255 - value, value / 3]
    });
    let crop = CropRecipe {
        size: 500,
        offset_x: 800,
        offset_y: -600,
        ..CropRecipe::default()
    };
    let look = with(LensRecipe {
        distortion: 70,
        ca_red: 100,
        ..LensRecipe::default()
    });
    let whole = rendered(&source, &look);
    let rect = crop.rect(211, 143);

    let cropped = rendered(
        &source,
        &Look {
            crop: Some(crop),
            ..look
        },
    );

    for y in 0..rect.height {
        for x in 0..rect.width {
            assert_eq!(at(&cropped, x, y), at(&whole, rect.x + x, rect.y + y), "({x}, {y})");
        }
    }
}

/// The place of the light of one channel along the middle row, right of `from`.
fn centre_of_light(picture: &PixelBuffer, channel: usize, from: i32) -> f64 {
    let (mut sum, mut weight) = (0.0, 0.0);
    for x in from..picture.width() {
        let value = f64::from(at(picture, x, picture.height() / 2)[channel]);
        sum += f64::from(x) * value;
        weight += value;
    }
    sum / weight
}

#[test]
fn colour_edges_bring_red_and_blue_onto_green() {
    // A bar 900 px from the middle whose red lies 1.002 times as far out, and whose blue 0.998 times.
    let bar = |x: i32, centre: f64| {
        let off = f64::from(x) - centre;
        (200.0 * (-off * off / 18.0).exp()).round() as u8
    };
    let source = image(2001, 9, |x, _| [bar(x, 1898.2), bar(x, 1900.0), bar(x, 1901.8)]);
    let look = with(LensRecipe {
        ca_red: 100,
        ca_blue: -100,
        ..LensRecipe::default()
    });

    let shown = rendered(&source, &look);

    let green = centre_of_light(&shown, 1, 1800);
    for channel in [0, 2] {
        let other = centre_of_light(&shown, channel, 1800);
        assert!((other - green).abs() < 0.3, "channel {channel}: {other} for {green}");
    }
}

#[test]
fn a_purple_fringe_beside_a_hard_edge_is_greyed_and_a_flat_area_is_not() {
    const PURPLE: [u8; 3] = [200, 60, 180];
    let source = image(6, 3, |x, _| if x == 0 { [255; 3] } else { PURPLE });
    let look = with(LensRecipe {
        defringe: 100,
        ..LensRecipe::default()
    });

    let shown = rendered(&source, &look);

    assert_eq!(at(&shown, 0, 1), [255; 3]);
    assert_eq!(at(&shown, 1, 1), [80, 60, 60]);
    for x in 2..6 {
        assert_eq!(at(&shown, x, 1), PURPLE);
    }
}

#[test]
fn a_weaker_edge_greys_less_of_a_fringe() {
    // The grey has a luma 70 above that of the purple (96): half way up the ramp.
    let source = image(2, 1, |x, _| if x == 0 { [166; 3] } else { [200, 60, 180] });
    let look = with(LensRecipe {
        defringe: 100,
        ..LensRecipe::default()
    });

    assert_eq!(at(&rendered(&source, &look), 1, 0), [140, 60, 120]);
}

#[test]
fn every_band_of_a_large_picture_sees_the_window_of_its_pixels() {
    const PURPLE: [u8; 3] = [200, 60, 180];
    // Split between threads; a window of radius 3.
    let source = image(4600, 300, |x, _| if x % 50 == 0 { [255; 3] } else { PURPLE });
    let look = with(LensRecipe {
        defringe: 100,
        ..LensRecipe::default()
    });

    let shown = rendered(&source, &look);

    for y in 0..shown.height() {
        for x in 0..shown.width() {
            let from_white = (x % 50).min(50 - x % 50);
            // The last white column is at 4550.
            let from_white = if x > 4550 { x - 4550 } else { from_white };
            let expected = match from_white {
                0 => [255; 3],
                1..=3 => [80, 60, 60],
                _ => PURPLE,
            };
            assert_eq!(at(&shown, x, y), expected, "({x}, {y})");
        }
    }
}
