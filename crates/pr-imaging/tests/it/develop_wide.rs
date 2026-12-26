//! The wide tone stage of `pr_imaging::develop` (Rust-only feature): there is no C# test to port.

use std::sync::atomic::{AtomicUsize, Ordering};

use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::render::{premultiply, render_look, render_look_local, unpremultiply};
use pr_imaging::develop::wide::{LocalStage, WIDE_MAX, WIDE_WHITE, WideLut, wide_of};
use pr_imaging::develop::{CropRecipe, DevelopTone, Geometry, Look, ToneRecipe, Vignette};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// Changes nothing.
struct Keep;

impl LocalStage for Keep {
    fn apply(&self, _x: f64, _y: f64, bgr: [u16; 3]) -> [u16; 3] {
        bgr
    }
}

/// Exposure in EV for every pixel, in linear light.
struct Expose(f64);

impl LocalStage for Expose {
    fn apply(&self, _x: f64, _y: f64, bgr: [u16; 3]) -> [u16; 3] {
        bgr.map(|value| {
            let encoded = f64::from(value) / f64::from(WIDE_WHITE);
            let linear = if encoded <= 0.040_45 {
                encoded / 12.92
            } else {
                ((encoded + 0.055) / 1.055).powf(2.4)
            } * self.0.exp2();
            let exposed = if linear <= 0.003_130_8 {
                linear * 12.92
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            // Not negative, and clipped to the wide range first.
            (exposed * f64::from(WIDE_WHITE)).round().min(f64::from(WIDE_MAX)) as u16
        })
    }
}

/// Every slider alone at both ends, all of them together, and strong exposure against the sliders that undo it.
fn extreme_recipes() -> Vec<(ToneRecipe, DevelopTone)> {
    let build = |values: [i32; 11]| {
        let [
            exposure,
            temperature,
            tint,
            contrast,
            highlights,
            shadows,
            whites,
            blacks,
            low,
            middle,
            high,
        ] = values;
        (
            ToneRecipe {
                exposure: exposure * 2,
                temperature,
                tint,
                contrast,
            },
            DevelopTone {
                highlights,
                shadows,
                whites,
                blacks,
                curve: [low, middle, high],
                ..DevelopTone::default()
            },
        )
    };
    let mut recipes = vec![build([0; 11])];
    for end in [-100, 100] {
        recipes.push(build([end; 11]));
        for slider in 0..11 {
            let mut values = [0; 11];
            values[slider] = end;
            recipes.push(build(values));
        }
    }
    recipes.push(build([100, 0, 0, 0, -100, 0, 0, 0, 0, 0, 0]));
    recipes.push(build([-100, 0, 0, 100, 100, 100, 100, -100, 0, 0, 0]));
    recipes
}

/// A buffer whose pixels walk through many values: every byte value occurs in every channel.
fn patterned(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let stride = usize::try_from(buffer.stride()).expect("stride");
    let bytes = buffer.bytes_mut().expect("bytes");
    for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            for (channel, byte) in pixel.iter_mut().enumerate() {
                *byte = u8::try_from((x + y * 13 + channel * 31) % 256).expect("byte");
            }
        }
    }
    buffer
}

#[test]
fn every_8_bit_value_gets_the_byte_of_the_8_bit_table() {
    for (tone, develop) in extreme_recipes() {
        let table = ToneLut::from_look(&tone, &develop);
        let wide = WideLut::from_look(&tone, &develop);
        for value in 0..=u8::MAX {
            let at = usize::from(value);
            assert_eq!(
                wide.apply([wide_of(value); 3]),
                [table.blue[at], table.green[at], table.red[at]],
                "{value}: {tone:?} {develop:?}"
            );
        }
    }
}

#[test]
fn the_curves_never_fall_over_the_whole_wide_range() {
    for (tone, develop) in extreme_recipes() {
        let wide = WideLut::from_look(&tone, &develop);
        let mut previous = [0u8; 3];
        for value in 0..=WIDE_MAX {
            let next = wide.apply([value; 3]);
            assert!(
                previous.iter().zip(next).all(|(&low, high)| low <= high),
                "{value}: {tone:?} {develop:?}"
            );
            previous = next;
        }
        assert_eq!(wide.apply([u16::MAX; 3]), previous, "{tone:?} {develop:?}");
    }
}

#[test]
fn a_value_between_two_nodes_is_interpolated() {
    let tone = ToneRecipe {
        exposure: 200,
        contrast: 100,
        ..ToneRecipe::default()
    };
    let wide = WideLut::from_look(&tone, &DevelopTone::default());
    // The curve is steep here: the node below 1927 alone would give 1.
    assert_eq!(wide.apply([1927; 3]), [2; 3]);
}

#[test]
fn a_local_change_and_the_opposite_exposure_return_every_value() {
    for (exposure, local) in [(100, -1.0), (-100, 1.0)] {
        let tone = ToneRecipe {
            exposure,
            ..ToneRecipe::default()
        };
        let wide = WideLut::from_look(&tone, &DevelopTone::default());
        for value in 0..=u8::MAX {
            let out = wide.apply(Expose(local).apply(0.0, 0.0, [wide_of(value); 3]));
            assert!(
                out.iter().all(|&byte| byte.abs_diff(value) <= 1),
                "{value} -> {out:?} with exposure {exposure}"
            );
        }
    }
    // 230 lifted by a stop lies over white on the way.
    assert!(Expose(1.0).apply(0.0, 0.0, [wide_of(230); 3])[0] > WIDE_WHITE);
}

#[test]
fn a_stage_that_changes_nothing_renders_as_without_it() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = patterned(256, 5, layout);
        for (tone, mut develop) in extreme_recipes() {
            // The stages around the tone, the detail included, so that the vignette is painted in its own pass.
            develop.saturation = 40;
            develop.vignette = Vignette {
                amount: -60,
                ..Vignette::default()
            };
            develop.detail.sharpen = 50;
            let look = Look {
                tone,
                develop: develop.clone(),
                ..Look::default()
            };
            let expected = render_look(&source, &look).expect("render").expect("edited");
            let actual = render_look_local(&source, &look, &Keep)
                .expect("render")
                .expect("edited");
            assert_eq!(
                actual.bytes().expect("bytes"),
                expected.bytes().expect("bytes"),
                "{layout:?} {tone:?} {develop:?}"
            );
        }
    }
}

#[test]
fn a_neutral_look_with_a_stage_that_changes_nothing_copies_the_picture() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        // Every colour is at most its alpha, as in a premultiplied picture.
        let mut source = PixelBuffer::allocate(256, 3, layout).expect("allocate");
        for (index, pixel) in source.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            let alpha = [0_u8, 128, 255][index / 256];
            let colour = u8::try_from((index % 256).min(usize::from(alpha))).expect("byte");
            pixel.copy_from_slice(&[colour, colour, colour, alpha]);
        }
        let copy = render_look_local(&source, &Look::default(), &Keep)
            .expect("render")
            .expect("painted");
        assert_eq!(
            copy.bytes().expect("bytes"),
            source.bytes().expect("bytes"),
            "{layout:?}"
        );
    }
}

#[test]
fn what_the_stage_returns_reaches_the_picture() {
    let stage = Expose(-1.0);
    let wide = WideLut::from_look(&ToneRecipe::default(), &DevelopTone::default());
    let shown = |bgr: [u8; 3]| wide.apply(stage.apply(0.0, 0.0, bgr.map(wide_of)));
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let mut source = PixelBuffer::allocate(3, 1, layout).expect("allocate");
        source
            .bytes_mut()
            .expect("bytes")
            .copy_from_slice(&[0, 0, 0, 0, 100, 60, 20, 128, 250, 150, 50, 255]);
        let expected: Vec<u8> = source
            .bytes()
            .expect("bytes")
            .chunks_exact(4)
            .flat_map(|pixel| {
                let (colour, alpha) = ([pixel[0], pixel[1], pixel[2]], pixel[3]);
                let [blue, green, red] = match (layout, alpha) {
                    (PixelLayout::Pbgra32, 0) => colour,
                    (PixelLayout::Pbgra32, 1..=254) => {
                        shown(colour.map(|value| unpremultiply(value, alpha))).map(|value| premultiply(value, alpha))
                    }
                    _ => shown(colour),
                };
                [blue, green, red, alpha]
            })
            .collect();
        let actual = render_look_local(&source, &Look::default(), &stage)
            .expect("render")
            .expect("painted");
        assert_ne!(expected, source.bytes().expect("bytes"), "{layout:?}");
        assert_eq!(actual.bytes().expect("bytes"), expected, "{layout:?}");
    }
}

/// Counts the pixels whose blue and green are not their own position.
struct Checked(AtomicUsize, AtomicUsize);

impl LocalStage for Checked {
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3] {
        let level = |wide: u16| f64::from(wide) / f64::from(wide_of(1));
        self.0.fetch_add(1, Ordering::Relaxed);
        if (level(bgr[0]), level(bgr[1])) != (x, y) {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
        bgr
    }
}

#[test]
fn the_stage_is_told_where_each_pixel_lies_in_the_source() {
    let (width, height) = (61, 43);
    let mut source = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for y in 0..height {
        let row = source.get_row_mut(y).expect("row");
        for (x, pixel) in (0..width).zip(row.chunks_exact_mut(4)) {
            let byte = |value: i32| u8::try_from(value).expect("byte");
            pixel.copy_from_slice(&[byte(x), byte(y), 0, 255]);
        }
    }
    let crop = CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 700,
        offset_x: 1000,
        offset_y: -500,
    };
    for turns in 0..4 {
        for crop in [None, Some(crop)] {
            let look = Look {
                geometry: Geometry {
                    turns,
                    straighten: 0,
                    ..Geometry::default()
                },
                crop,
                ..Look::default()
            };
            let stage = Checked(AtomicUsize::new(0), AtomicUsize::new(0));
            let shown = render_look_local(&source, &look, &stage)
                .expect("render")
                .expect("painted");
            let pixels = usize::try_from(shown.width() * shown.height()).expect("pixels");
            assert_eq!(stage.0.load(Ordering::Relaxed), pixels, "{turns} {crop:?}");
            assert_eq!(stage.1.load(Ordering::Relaxed), 0, "{turns} {crop:?}");
        }
    }
}
