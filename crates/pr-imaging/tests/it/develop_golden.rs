//! Golden pixels of the quick edit (Rust-only): the renderer as it was before the single `Look` entry point, kept here
//! verbatim (tables and pixel loops, on one thread) as the reference. An old recipe must give the same bytes for ever.

use pr_imaging::develop::render::render_look;
use pr_imaging::develop::{CropRecipe, Look, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

mod reference {
    use pr_imaging::develop::{CropRecipe, CropRect, ToneRecipe};
    use pr_imaging::pixels::{PixelBuffer, PixelLayout};

    const TEMPERATURE_EV: f64 = 0.5;
    const TINT_EV: f64 = 0.3;

    struct ToneLut {
        blue: [u8; 256],
        green: [u8; 256],
        red: [u8; 256],
    }

    fn from_recipe(recipe: &ToneRecipe) -> ToneLut {
        let recipe = recipe.clamped();
        if recipe.is_neutral() {
            let table = identity_table();
            return ToneLut {
                blue: table,
                green: table,
                red: table,
            };
        }
        let exposure = f64::from(recipe.exposure) / 100.0;
        let warm = f64::from(recipe.temperature) / 100.0 * TEMPERATURE_EV;
        let tint = f64::from(recipe.tint) / 100.0 * TINT_EV;
        let slope = 1.0 + f64::from(recipe.contrast) / 100.0;
        ToneLut {
            blue: channel_table(exposure - warm, slope),
            green: channel_table(exposure - tint, slope),
            red: channel_table(exposure + warm, slope),
        }
    }

    fn identity_table() -> [u8; 256] {
        let mut table = [0u8; 256];
        for (slot, value) in table.iter_mut().zip(0..=u8::MAX) {
            *slot = value;
        }
        table
    }

    fn channel_table(stops: f64, slope: f64) -> [u8; 256] {
        let gain = stops.exp2();
        let mut table = [0u8; 256];
        for (slot, input) in table.iter_mut().zip(0..=u8::MAX) {
            let linear = srgb_to_linear(f64::from(input) / 255.0) * gain;
            let encoded = linear_to_srgb(linear.clamp(0.0, 1.0));
            let contrasted = ((encoded - 0.5) * slope + 0.5).clamp(0.0, 1.0);
            *slot = (contrasted * 255.0).round() as u8;
        }
        table
    }

    fn srgb_to_linear(value: f64) -> f64 {
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }

    fn linear_to_srgb(value: f64) -> f64 {
        if value <= 0.003_130_8 {
            value * 12.92
        } else {
            1.055 * value.powf(1.0 / 2.4) - 0.055
        }
    }

    /// Width, height and bytes of the edited picture; `None` when nothing changes.
    pub fn render_edit(src: &PixelBuffer, tone: &ToneRecipe, crop: Option<&CropRecipe>) -> Option<(i32, i32, Vec<u8>)> {
        let table = from_recipe(tone);
        let identity = identity_table();
        let neutral = table.blue == identity && table.green == identity && table.red == identity;
        let full = CropRect {
            x: 0,
            y: 0,
            width: src.width(),
            height: src.height(),
        };
        let rect = crop.map_or(full, |crop| crop.rect(src.width(), src.height()));
        let lut = (!neutral).then_some(&table);
        if lut.is_none() && rect == full {
            return None;
        }
        let source = src.bytes().expect("bytes");
        let src_stride = usize::try_from(src.stride()).expect("stride");
        let width = usize::try_from(rect.width).expect("width");
        let height = usize::try_from(rect.height).expect("height");
        let left = usize::try_from(rect.x).expect("x") * 4;
        let top = usize::try_from(rect.y).expect("y");
        let mut target = vec![0u8; width * height * 4];
        for (from, to) in source
            .chunks_exact(src_stride)
            .skip(top)
            .zip(target.chunks_exact_mut(width * 4))
        {
            let from = &from[left..left + to.len()];
            match lut {
                Some(lut) => tone_rows(src.layout(), lut, from, to),
                None => to.copy_from_slice(from),
            }
        }
        Some((rect.width, rect.height, target))
    }

    fn tone_rows(layout: PixelLayout, lut: &ToneLut, source: &[u8], target: &mut [u8]) {
        let pixels = source.chunks_exact(4).zip(target.chunks_exact_mut(4));
        match layout {
            PixelLayout::Bgr32 => {
                for (from, to) in pixels {
                    to[0] = lut.blue[usize::from(from[0])];
                    to[1] = lut.green[usize::from(from[1])];
                    to[2] = lut.red[usize::from(from[2])];
                    to[3] = from[3];
                }
            }
            PixelLayout::Pbgra32 => {
                for (from, to) in pixels {
                    tone_premultiplied(lut, from, to);
                }
            }
        }
    }

    fn tone_premultiplied(lut: &ToneLut, from: &[u8], to: &mut [u8]) {
        let alpha = from[3];
        to[3] = alpha;
        match alpha {
            0 => {
                to[0] = from[0];
                to[1] = from[1];
                to[2] = from[2];
            }
            255 => {
                to[0] = lut.blue[usize::from(from[0])];
                to[1] = lut.green[usize::from(from[1])];
                to[2] = lut.red[usize::from(from[2])];
            }
            _ => {
                to[0] = premultiply(lut.blue[usize::from(unpremultiply(from[0], alpha))], alpha);
                to[1] = premultiply(lut.green[usize::from(unpremultiply(from[1], alpha))], alpha);
                to[2] = premultiply(lut.red[usize::from(unpremultiply(from[2], alpha))], alpha);
            }
        }
    }

    fn unpremultiply(colour: u8, alpha: u8) -> u8 {
        let alpha = u32::from(alpha);
        let value = (u32::from(colour) * 255 + alpha / 2) / alpha;
        u8::try_from(value.min(255)).unwrap_or(u8::MAX)
    }

    fn premultiply(colour: u8, alpha: u8) -> u8 {
        let value = (u32::from(colour) * u32::from(alpha) + 127) / 255;
        u8::try_from(value).unwrap_or(alpha)
    }
}

/// The entry point under test.
fn edited(src: &PixelBuffer, tone: &ToneRecipe, crop: Option<&CropRecipe>) -> Option<PixelBuffer> {
    let look = Look {
        tone: *tone,
        crop: crop.copied(),
        ..Look::default()
    };
    render_look(src, &look).expect("render")
}

/// Every channel walks through many values; in `Pbgra32` the alpha takes the special and the odd values, also below the
/// colour.
fn patterned(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    const ALPHAS: [u8; 8] = [0, 1, 3, 127, 128, 254, 255, 77];
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let stride = usize::try_from(buffer.stride()).expect("stride");
    let bytes = buffer.bytes_mut().expect("bytes");
    for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            for (channel, byte) in pixel.iter_mut().enumerate() {
                *byte = u8::try_from((x * 7 + y * 13 + channel * 31) % 256).expect("byte");
            }
            if layout == PixelLayout::Pbgra32 {
                pixel[3] = ALPHAS[(x + y) % ALPHAS.len()];
            }
        }
    }
    buffer
}

fn tone(exposure: i32, temperature: i32, tint: i32, contrast: i32) -> ToneRecipe {
    ToneRecipe {
        exposure,
        temperature,
        tint,
        contrast,
    }
}

fn crops() -> [Option<CropRecipe>; 3] {
    let part = CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 730,
        offset_x: 310,
        offset_y: -420,
    };
    [None, Some(part), Some(CropRecipe::default())]
}

fn assert_same(src: &PixelBuffer, tone: &ToneRecipe, crop: Option<&CropRecipe>) {
    let expected = reference::render_edit(src, tone, crop);
    let actual = edited(src, tone, crop).map(|out| (out.width(), out.height(), out.bytes().expect("bytes").to_vec()));
    let (width, height) = (src.width(), src.height());
    assert!(
        expected == actual,
        "{width}x{height} {:?} {tone:?} {crop:?}",
        src.layout()
    );
}

#[test]
fn old_recipes_give_the_same_bytes_as_the_first_renderer() {
    let tones = [
        tone(0, 0, 0, 0),
        tone(1, 0, 0, 0),
        tone(80, 30, -20, 40),
        tone(-130, -55, 65, -35),
        tone(200, 100, 100, 100),
        tone(-200, -100, -100, -100),
        tone(0, 0, 0, 50),
    ];
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = patterned(61, 43, layout);
        for tone in &tones {
            for crop in crops() {
                assert_same(&source, tone, crop.as_ref());
            }
        }
    }
}

#[test]
fn a_picture_above_one_megapixel_gives_the_same_bytes_as_the_first_renderer() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = patterned(1400, 1100, layout);
        for crop in crops() {
            assert_same(&source, &tone(60, 20, -10, 15), crop.as_ref());
        }
    }
}
