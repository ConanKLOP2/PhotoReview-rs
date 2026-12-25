//! Rust-only (Develop): the colour mixer. The expected values come from a separate script of the same integer formulas.

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::develop::color::ColorTable;
use pr_imaging::develop::mix::MixTable;
use pr_imaging::develop::render::{PARALLEL_MIN_PIXELS, premultiply, render_look, render_look_owned, unpremultiply};
use pr_imaging::develop::{COLOR_BANDS, ColorMix, DevelopTone, Geometry, Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const RED: usize = 0;
const GREEN: usize = 3;
const AQUA: usize = 4;
const BLUE: usize = 5;

#[derive(Clone, Copy)]
enum Slider {
    Hue,
    Saturation,
    Luminance,
}

fn one(slider: Slider, range: usize, value: i8) -> ColorMix {
    let mut mix = ColorMix::default();
    let values = match slider {
        Slider::Hue => &mut mix.hue,
        Slider::Saturation => &mut mix.saturation,
        Slider::Luminance => &mut mix.luminance,
    };
    values[range] = value;
    mix
}

fn all(value: i8) -> ColorMix {
    ColorMix {
        hue: [value; COLOR_BANDS],
        saturation: [value; COLOR_BANDS],
        luminance: [value; COLOR_BANDS],
    }
}

fn table(mix: ColorMix) -> MixTable {
    MixTable::of(&mix).expect("table")
}

/// [`MixTable::apply`] with red first.
fn apply(table: &MixTable, [red, green, blue]: [u8; 3]) -> [u8; 3] {
    let [blue, green, red] = table.apply([blue, green, red]);
    [red, green, blue]
}

fn largest_step(colours: &[[u8; 3]]) -> u8 {
    colours
        .windows(2)
        .flat_map(|pair| pair[0].iter().zip(&pair[1]).map(|(from, to)| from.abs_diff(*to)))
        .max()
        .unwrap_or(0)
}

#[test]
fn a_neutral_mix_needs_no_table() {
    assert!(MixTable::of(&ColorMix::default()).is_none());
}

#[test]
fn one_slider_moves_the_colours_of_its_range_only() {
    use Slider::{Hue, Luminance, Saturation};
    for (slider, range, value, from, expected) in [
        (Hue, RED, 100, [255, 0, 0], [255, 80, 0]),
        (Hue, RED, -100, [255, 0, 0], [255, 0, 80]),
        (Hue, GREEN, 100, [0, 255, 0], [0, 255, 80]),
        (Saturation, RED, -100, [255, 0, 0], [54, 54, 54]),
        (Saturation, RED, 100, [200, 100, 100], [255, 79, 79]),
        (Luminance, RED, 100, [255, 0, 0], [255, 128, 128]),
        (Luminance, BLUE, -100, [0, 0, 255], [0, 0, 127]),
        (Luminance, RED, -100, [200, 50, 50], [100, 25, 25]),
        // Between red and orange: the blend is a smoothstep, a linear one gives 91 for green.
        (Hue, RED, 100, [255, 30, 0], [255, 99, 0]),
        // Orange only.
        (Hue, RED, 100, [200, 125, 50], [200, 125, 50]),
        (Hue, AQUA, 100, [0, 0, 255], [0, 0, 255]),
    ] {
        let table = table(one(slider, range, value));
        assert_eq!(apply(&table, from), expected, "{from:?} {range} {value}");
    }
}

#[test]
fn the_luminance_of_a_range_still_acts_when_its_saturation_is_removed() {
    let mut mix = one(Slider::Saturation, RED, -100);
    mix.luminance[RED] = 100;
    assert_eq!(apply(&table(mix), [200, 100, 100]), [188, 188, 188]);
}

#[test]
fn a_value_below_the_range_behaves_as_its_limit() {
    for slider in [Slider::Hue, Slider::Saturation, Slider::Luminance] {
        assert_eq!(table(one(slider, RED, i8::MIN)), table(one(slider, RED, -100)));
    }
}

#[test]
fn a_grey_pixel_is_unchanged_with_every_slider_at_its_limit() {
    for value in [100, -100] {
        let table = table(all(value));
        for level in 0..=u8::MAX {
            assert_eq!(table.apply([level; 3]), [level; 3], "{value}");
        }
    }
}

#[test]
fn every_saturation_at_minus_100_is_the_grey_of_the_saturation_slider() {
    let mix = table(ColorMix {
        saturation: [-100; COLOR_BANDS],
        ..ColorMix::default()
    });
    let color = ColorTable::of(&DevelopTone {
        saturation: -100,
        ..DevelopTone::default()
    })
    .expect("table");
    for blue in (0..=u8::MAX).step_by(5) {
        for green in (0..=u8::MAX).step_by(5) {
            for red in (0..=u8::MAX).step_by(5) {
                let pixel = [blue, green, red];
                assert_eq!(mix.apply(pixel), color.apply(pixel), "{pixel:?}");
            }
        }
    }
}

#[test]
fn a_sweep_over_all_hues_stays_continuous() {
    // Full-strength colours once round the circle and back to red.
    let sweep: Vec<[u8; 3]> = (0..=1536_i32)
        .map(|step| {
            let hue = step % 1536;
            let x = u8::try_from((255 * (hue & 255) + 128) >> 8).expect("a channel");
            match hue >> 8 {
                0 => [255, x, 0],
                1 => [255 - x, 255, 0],
                2 => [0, 255, x],
                3 => [0, 255 - x, 255],
                4 => [x, 0, 255],
                _ => [255, 0, 255 - x],
            }
        })
        .collect();
    for slider in [Slider::Hue, Slider::Saturation, Slider::Luminance] {
        for range in 0..COLOR_BANDS {
            for value in [100, -100] {
                let table = table(one(slider, range, value));
                let turned: Vec<[u8; 3]> = sweep.iter().map(|&colour| apply(&table, colour)).collect();
                assert!(largest_step(&turned) <= 5, "{range} {value}: {}", largest_step(&turned));
            }
        }
    }
}

#[test]
fn luminance_rises_smoothly_from_grey() {
    for value in [100, -100] {
        let table = table(one(Slider::Luminance, RED, value));
        let ramp: Vec<[u8; 3]> = (0..=64).map(|spread| apply(&table, [128 + spread, 128, 128])).collect();
        assert!(largest_step(&ramp) <= 5, "{value}: {}", largest_step(&ramp));
    }
}

fn look_of(mix: ColorMix) -> Look {
    Look {
        develop: DevelopTone {
            mix,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

/// A few hues and alphas, different from pixel to pixel; premultiplied layouts keep the colour under the alpha.
fn picture(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (index, pixel) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let alpha = [0, 1, 128, 254, 255][index % 5];
        let colour = [index * 7, index * 3 + 90, index / 11].map(|value| u8::try_from(value % 256).expect("a byte"));
        for (to, from) in pixel.iter_mut().zip(colour) {
            *to = match layout {
                PixelLayout::Bgr32 => from,
                PixelLayout::Pbgra32 => premultiply(from, alpha),
            };
        }
        pixel[3] = alpha;
    }
    buffer
}

/// What the mix alone makes of `source`, pixel by pixel.
fn mixed(table: &MixTable, source: &[u8], layout: PixelLayout) -> Vec<u8> {
    source
        .chunks_exact(4)
        .flat_map(|pixel| {
            let colour = [pixel[0], pixel[1], pixel[2]];
            let alpha = pixel[3];
            let [blue, green, red] = match (layout, alpha) {
                (PixelLayout::Bgr32, _) | (PixelLayout::Pbgra32, 255) => table.apply(colour),
                (PixelLayout::Pbgra32, 0) => colour,
                (PixelLayout::Pbgra32, _) => table
                    .apply(colour.map(|channel| unpremultiply(channel, alpha)))
                    .map(|channel| premultiply(channel, alpha)),
            };
            [blue, green, red, alpha]
        })
        .collect()
}

#[test]
fn a_look_with_only_the_mix_keeps_the_alpha_and_never_exceeds_it() {
    let source = picture(50, 40, PixelLayout::Pbgra32);
    let mix = all(100);
    let out = render_look(&source, &look_of(mix)).expect("render").expect("an image");
    let out = out.bytes().expect("bytes");
    assert_eq!(
        out,
        mixed(&table(mix), source.bytes().expect("bytes"), PixelLayout::Pbgra32)
    );
    for (from, to) in source.bytes().expect("bytes").chunks_exact(4).zip(out.chunks_exact(4)) {
        assert_eq!(to[3], from[3]);
        assert!(to[..3].iter().all(|&channel| channel <= to[3]), "{to:?}");
    }
}

#[test]
fn the_copying_owned_and_turned_renders_agree_on_a_large_picture() {
    let (width, height) = (1100, 1000);
    assert!(i64::from(width) * i64::from(height) >= PARALLEL_MIN_PIXELS);
    let mix = all(60);
    let look = look_of(mix);
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = picture(width, height, layout);
        let expected = mixed(&table(mix), source.bytes().expect("bytes"), layout);

        let copy = render_look(&source, &look).expect("render").expect("an image");
        assert!(copy.bytes().expect("bytes") == expected, "{layout:?}");

        let turned = Look {
            geometry: Geometry {
                turns: 1,
                ..Geometry::default()
            },
            ..look.clone()
        };
        let turned = render_look(&source, &turned).expect("render").expect("an image");
        assert_eq!((turned.width(), turned.height()), (height, width));
        let (across, down) = (1100_usize, 1000_usize);
        // A quarter turn clockwise: column `x` of the result is row `down - 1 - x` of the source.
        let clockwise: Vec<u8> = (0..across)
            .flat_map(|y| (0..down).map(move |x| ((down - 1 - x) * across + y) * 4))
            .flat_map(|at| expected[at..at + 4].iter().copied())
            .collect();
        assert!(turned.bytes().expect("bytes") == clockwise, "{layout:?}");

        let owned = render_look_owned(Arc::new(source), &look, RenderScale::FULL, &CancelToken::new()).expect("render");
        assert!(owned.bytes().expect("bytes") == expected, "{layout:?}");
    }
}

#[test]
fn the_mix_runs_before_the_saturation() {
    let mut source = PixelBuffer::allocate(1, 1, PixelLayout::Bgr32).expect("allocate");
    source.bytes_mut().expect("bytes").copy_from_slice(&[255, 0, 0, 7]);
    let look = Look {
        develop: DevelopTone {
            saturation: -100,
            mix: one(Slider::Luminance, BLUE, -100),
            ..DevelopTone::default()
        },
        ..Look::default()
    };
    let out = render_look(&source, &look).expect("render").expect("an image");
    // Saturation first would leave a grey pixel, which the mix does not touch: 19.
    assert_eq!(out.bytes().expect("bytes"), [9, 9, 9, 7]);
}

/// Every third level of each channel through all the stages of the mix. The hash was taken from the first version of the
/// mixer, which divided for the hue and chose the sector with a `match`: a faster one must give the same bytes.
#[test]
fn a_mix_of_all_three_sliders_keeps_its_bytes() {
    let table = table(ColorMix {
        hue: [100, -100, 60, -60, 30, -30, 0, 100],
        saturation: [-100, 100, 0, 50, -50, 0, 25, -25],
        luminance: [50, 0, -100, 100, 0, -50, 75, 0],
    });
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for blue in (0..=u8::MAX).step_by(3) {
        for green in (0..=u8::MAX).step_by(3) {
            for red in (0..=u8::MAX).step_by(3) {
                for byte in table.apply([blue, green, red]) {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
                }
            }
        }
    }
    assert_eq!(hash, 0xa85f_1e3a_ee7f_bee3);
}
