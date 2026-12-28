#![cfg(windows)]
//! Drawing through a colour table (`gfx::lut`, `DrawContext::set_image_table`), on offscreen WARP surfaces. No window is
//! shown; run them with `--include-ignored`.

use pr_app::services::render::surface::ImageTable;
use pr_app::services::render::tiled::{GpuTile, TiledGpuImage};
use pr_app::viewport::render_geometry::{ImageInterpolation, compute_tiles};
use pr_imaging::display_lut::DisplayLut;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::host::main_window::image_area::draw_in_area;
use pr_platform_win::render::device::DeviceResources;
use pr_platform_win::render::draw_context::{ColorF, D2dDrawContext, Matrix3x2, RectD};
use pr_platform_win::render::surface::{D2dRenderSurface, PresentResult};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_NONE, ID2D1Bitmap1};

const WIDTH: i32 = 96;
const HEIGHT: i32 = 64;
const BLACK: ColorF = ColorF {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

type Image = TiledGpuImage<ID2D1Bitmap1>;

fn surface() -> D2dRenderSurface {
    D2dRenderSurface::create_offscreen_surface(128, 96, 1.0, false).unwrap()
}

/// The colour of the test picture at `(x, y)`, as R, G, B.
fn picture_colour(x: i32, y: i32) -> [u8; 3] {
    [(x * 2 + y) % 256, (y * 3 + x) % 256, (x + 128) % 256].map(|v| v as u8)
}

fn pixels(layout: PixelLayout, fourth: u8, colour: impl Fn(i32, i32) -> [u8; 3]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, layout).unwrap();
    for y in 0..HEIGHT {
        let row = buffer.get_row_mut(y).unwrap();
        for (x, texel) in (0..WIDTH).zip(row.chunks_exact_mut(4)) {
            let [r, g, b] = colour(x, y);
            texel.copy_from_slice(&[b, g, r, fourth]);
        }
    }
    buffer
}

fn picture() -> PixelBuffer {
    pixels(PixelLayout::Pbgra32, 255, picture_colour)
}

fn upload(resources: &DeviceResources, buffer: &PixelBuffer, max_tile: i32) -> Image {
    let bytes = buffer.bytes().unwrap();
    let stride = buffer.stride() as usize;
    let alpha_mode = if buffer.layout() == PixelLayout::Pbgra32 {
        D2D1_ALPHA_MODE_PREMULTIPLIED
    } else {
        D2D1_ALPHA_MODE_IGNORE
    };
    let tiles = compute_tiles(WIDTH, HEIGHT, max_tile, 4)
        .unwrap()
        .iter()
        .map(|spec| {
            let texture = spec.texture;
            let offset = texture.y as usize * stride + texture.x as usize * 4;
            let bitmap = resources
                .create_bitmap(
                    texture.width,
                    texture.height,
                    Some(&bytes[offset..]),
                    stride as u32,
                    alpha_mode,
                    D2D1_BITMAP_OPTIONS_NONE,
                )
                .unwrap();
            GpuTile::new(*spec, Some(bitmap))
        })
        .collect();
    let image = TiledGpuImage::new(buffer, tiles, resources.generation());
    image.set_uploaded_rows(HEIGHT);
    image
}

/// A table of `size` points per axis whose point for the input `(r, g, b)` holds `f([r, g, b])`.
fn table(size: usize, f: impl Fn([u8; 3]) -> [u8; 3]) -> DisplayLut {
    let level = |i: usize| ((i * 255 + (size - 1) / 2) / (size - 1)) as u8;
    let points: Vec<[u8; 3]> = (0..size * size * size)
        .map(|i| f([level(i % size), level(i / size % size), level(i / size / size)]))
        .collect();
    DisplayLut::from_rgb(size, &points).unwrap()
}

fn identity() -> DisplayLut {
    table(17, |rgb| rgb)
}

fn frame(surface: &mut D2dRenderSurface, draw: impl FnOnce(&mut D2dDrawContext)) -> PixelBuffer {
    let context = surface.begin_draw_context().unwrap();
    context.clear(BLACK);
    draw(context);
    let read = context
        .try_read_pixels()
        .unwrap()
        .expect("offscreen surfaces read back");
    assert_eq!(surface.end_draw_and_present().unwrap(), PresentResult::Presented);
    read
}

/// The whole image at `(3, 5)`, scaled by `scale`.
fn show(surface: &mut D2dRenderSurface, image: &Image, table: ImageTable, scale: f64, opacity: f32) -> PixelBuffer {
    let destination = RectD {
        x: 3.0,
        y: 5.0,
        width: f64::from(WIDTH) * scale,
        height: f64::from(HEIGHT) * scale,
    };
    let interpolation = ImageInterpolation::HighQualityCubic;
    frame(surface, |context| {
        context.set_image_table(table).unwrap();
        context.draw_image(image, destination, None, interpolation, opacity);
        assert_eq!(context.skipped_image_draws(), 0);
    })
}

/// R, G, B of the target pixel.
fn rgb_at(buffer: &PixelBuffer, x: i32, y: i32) -> [u8; 3] {
    let row = buffer.get_row(y).unwrap();
    let at = x as usize * 4;
    [row[at + 2], row[at + 1], row[at]]
}

fn assert_close(actual: &PixelBuffer, expected: &PixelBuffer, tolerance: u8) {
    let (a, e) = (actual.bytes().unwrap(), expected.bytes().unwrap());
    assert_eq!(a.len(), e.len());
    let worst = a.iter().zip(e).map(|(a, e)| a.abs_diff(*e)).max().unwrap_or(0);
    assert!(worst <= tolerance, "a channel differs by {worst}");
}

/// Like [`assert_close`] for the target pixels `x0..x1` by `y0..y1` only.
fn assert_close_in(actual: &PixelBuffer, expected: &PixelBuffer, tolerance: u8, [x0, y0, x1, y1]: [i32; 4]) {
    for y in y0..y1 {
        for x in x0..x1 {
            let (a, e) = (rgb_at(actual, x, y), rgb_at(expected, x, y));
            assert!(
                a.iter().zip(e).all(|(a, e)| a.abs_diff(e) <= tolerance),
                "({x}, {y}): {a:?} instead of {e:?}"
            );
        }
    }
}

/// Every pixel of the picture drawn at 100 % equals `lut.apply` of its colour.
fn assert_applied(read: &PixelBuffer, lut: &DisplayLut) {
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let expected = lut.apply(picture_colour(x, y));
            let actual = rgb_at(read, x + 3, y + 5);
            assert!(
                actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 1),
                "({x}, {y}): {actual:?} instead of {expected:?}"
            );
        }
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn identity_table_equals_the_plain_draw_at_full_size_and_shrunk() {
    let mut surface = surface();
    surface.set_tables(Some(identity()), None);
    let image = upload(surface.resources(), &picture(), 16384);
    for scale in [1.0, 0.37] {
        let plain = show(&mut surface, &image, ImageTable::None, scale, 1.0);
        let through = show(&mut surface, &image, ImageTable::Screen, scale, 1.0);
        assert_close(&through, &plain, 1);
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn a_screen_selection_without_a_screen_table_draws_the_bitmap_itself() {
    let mut surface = surface();
    let image = upload(surface.resources(), &picture(), 16384);
    let plain = show(&mut surface, &image, ImageTable::None, 0.37, 1.0);
    let screen = show(&mut surface, &image, ImageTable::Screen, 0.37, 1.0);
    assert_close(&screen, &plain, 0);
}

// Identity and a red/blue swap look the same with the two layouts confused; a rotation of the channels does not.
#[test]
#[ignore = "native: needs desktop"]
fn rotating_table_fixes_the_axis_and_byte_order() {
    let mut surface = surface();
    surface.set_tables(Some(table(17, |[r, g, b]| [g, b, r])), None);
    let buffer = pixels(PixelLayout::Pbgra32, 255, |_, _| [220, 120, 30]);
    let image = upload(surface.resources(), &buffer, 16384);
    let read = show(&mut surface, &image, ImageTable::Screen, 1.0, 1.0);
    let actual = rgb_at(&read, 40, 30);
    assert!(
        actual.iter().zip([120, 30, 220]).all(|(a, e)| a.abs_diff(e) <= 1),
        "{actual:?}"
    );
}

#[test]
#[ignore = "native: needs desktop"]
fn proof_table_result_is_close_to_the_cpu_reference() {
    let lut = table(17, |[r, g, b]| {
        let square = u16::from(r) * u16::from(r) / 255;
        [square as u8, 255 - g, u16::midpoint(u16::from(r), u16::from(b)) as u8]
    });
    let mut surface = surface();
    surface.set_tables(None, Some(lut.clone()));
    let image = upload(surface.resources(), &picture(), 16384);
    let read = show(&mut surface, &image, ImageTable::Proof, 1.0, 1.0);
    assert_applied(&read, &lut);
}

#[test]
#[ignore = "native: needs desktop"]
fn the_fourth_byte_of_an_opaque_bitmap_is_ignored() {
    let lut = table(17, |[r, g, b]| [b, g, r]);
    let mut surface = surface();
    surface.set_tables(Some(lut.clone()), None);
    for fourth in [0, 0x55] {
        let buffer = pixels(PixelLayout::Bgr32, fourth, picture_colour);
        let image = upload(surface.resources(), &buffer, 16384);
        let read = show(&mut surface, &image, ImageTable::Screen, 1.0, 1.0);
        assert_applied(&read, &lut);
    }
}

// A fine checkerboard of black and white: the table maps both to black and only mid grey to white.
#[test]
#[ignore = "native: needs desktop"]
fn the_table_applies_before_scaling() {
    let lut = table(3, |rgb| rgb.map(|v| if v == 128 { 255 } else { 0 }));
    let mut surface = surface();
    surface.set_tables(Some(lut), None);
    let buffer = pixels(PixelLayout::Pbgra32, 255, |x, y| {
        if (x + y) % 2 == 0 { [0; 3] } else { [255; 3] }
    });
    let image = upload(surface.resources(), &buffer, 16384);
    let plain = show(&mut surface, &image, ImageTable::None, 0.37, 1.0);
    assert!(rgb_at(&plain, 20, 17)[0].abs_diff(127) <= 8, "the plain draw is grey");
    let through = show(&mut surface, &image, ImageTable::Screen, 0.37, 1.0);
    assert!(rgb_at(&through, 20, 17)[0] <= 8);
}

#[test]
#[ignore = "native: needs desktop"]
fn half_opacity_equals_the_plain_half_opacity() {
    let mut surface = surface();
    surface.set_tables(Some(identity()), None);
    let image = upload(surface.resources(), &picture(), 16384);
    for scale in [1.0, 0.37] {
        let plain = show(&mut surface, &image, ImageTable::None, scale, 0.5);
        let through = show(&mut surface, &image, ImageTable::Screen, scale, 0.5);
        assert_close(&through, &plain, 1);
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn several_tiles_leave_no_seams() {
    let mut surface = surface();
    surface.set_tables(Some(identity()), None);
    let image = upload(surface.resources(), &picture(), 32);
    assert!(image.tiles().len() > 1);
    for scale in [1.0, 0.37] {
        let plain = show(&mut surface, &image, ImageTable::None, scale, 1.0);
        let through = show(&mut surface, &image, ImageTable::Screen, scale, 1.0);
        assert_close(&through, &plain, 2);
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn the_tables_work_again_after_the_device_is_recreated() {
    let lut = table(17, |[r, g, b]| [g, b, r]);
    let mut surface = surface();
    surface.set_tables(Some(lut.clone()), None);
    let image = upload(surface.resources(), &picture(), 16384);
    show(&mut surface, &image, ImageTable::Screen, 1.0, 1.0);
    drop(image);
    surface.recreate_device().unwrap();
    let image = upload(surface.resources(), &picture(), 16384);
    let read = show(&mut surface, &image, ImageTable::Screen, 1.0, 1.0);
    assert_applied(&read, &lut);
}

#[test]
#[ignore = "native: needs desktop"]
fn a_selection_lasts_one_frame_and_proof_without_a_table_is_refused() {
    let mut surface = surface();
    surface.set_tables(Some(table(17, |[r, g, b]| [g, b, r])), None);
    let image = upload(surface.resources(), &picture(), 16384);
    let plain = show(&mut surface, &image, ImageTable::None, 1.0, 1.0);
    show(&mut surface, &image, ImageTable::Screen, 1.0, 1.0);
    let destination = RectD {
        x: 3.0,
        y: 5.0,
        width: f64::from(WIDTH),
        height: f64::from(HEIGHT),
    };
    let next = frame(&mut surface, |context| {
        context.draw_image(&image, destination, None, ImageInterpolation::HighQualityCubic, 1.0);
    });
    assert_close(&next, &plain, 0);

    let refused = frame(&mut surface, |context| {
        context.set_image_table(ImageTable::Screen).unwrap();
        assert!(context.set_image_table(ImageTable::Proof).is_err());
        // The workspace layout draws through a wrapper, which must pass the selection (and its refusal) on.
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 128.0,
            height: 96.0,
        };
        draw_in_area(context, Some(area), |inner| {
            assert!(inner.set_image_table(ImageTable::Proof).is_err());
        });
        context.draw_image(&image, destination, None, ImageInterpolation::HighQualityCubic, 1.0);
    });
    assert_close(&refused, &plain, 0);
}

// A cropped draw starts inside the texture: the table path has to place that corner at the destination's corner.
#[test]
#[ignore = "native: needs desktop"]
fn a_cropped_source_lands_where_the_plain_draw_puts_it() {
    let source = RectD {
        x: 20.0,
        y: 10.0,
        width: 40.0,
        height: 30.0,
    };
    let mut surface = surface();
    surface.set_tables(Some(identity()), None);
    for max_tile in [16384, 32] {
        let image = upload(surface.resources(), &picture(), max_tile);
        // The margin keeps the filtering at the edge of the crop out of the comparison of the scaled draws.
        for (scale, margin) in [(1.0, 0), (0.37, 2), (2.5, 5)] {
            let destination = RectD {
                x: 3.0,
                y: 5.0,
                width: source.width * scale,
                height: source.height * scale,
            };
            let mut draw = |table| {
                frame(&mut surface, |context| {
                    context.set_image_table(table).unwrap();
                    let interpolation = ImageInterpolation::HighQualityCubic;
                    context.draw_image(&image, destination, Some(source), interpolation, 1.0);
                })
            };
            let plain = draw(ImageTable::None);
            let through = draw(ImageTable::Screen);
            let inside = [
                3 + margin,
                5 + margin,
                destination.right() as i32 - margin,
                destination.bottom() as i32 - margin,
            ];
            assert_close_in(&through, &plain, 2, inside);
        }
    }
}

// A scaled display, a pushed transform and the EXIF rotation all reach the table path.
#[test]
#[ignore = "native: needs desktop"]
fn dpi_and_the_frame_transform_apply_to_the_table_draw() {
    let mut surface = D2dRenderSurface::create_offscreen_surface(192, 192, 1.5, false).unwrap();
    surface.set_tables(Some(identity()), None);
    let image = upload(surface.resources(), &picture(), 16384);
    // Device pixels (21, 21) to (117, 165) for the rotated picture, and (135, 21) to (150, 36) for the rectangle.
    let destination = RectD {
        x: 4.0,
        y: 6.0,
        width: f64::from(HEIGHT),
        height: f64::from(WIDTH),
    };
    let marker = RectD {
        x: 80.0,
        y: 6.0,
        width: 10.0,
        height: 10.0,
    };
    let white = ColorF {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let mut draw = |table| {
        frame(&mut surface, |context| {
            context.set_image_table(table).unwrap();
            context.push_transform(Matrix3x2::translation(10.0, 8.0));
            let interpolation = ImageInterpolation::HighQualityCubic;
            context.draw_image_oriented(&image, destination, 6, None, interpolation, 1.0);
            context.fill_rectangle(marker, white);
            context.pop_transform().unwrap();
        })
    };
    let plain = draw(ImageTable::None);
    let through = draw(ImageTable::Screen);
    assert_close_in(&through, &plain, 2, [24, 24, 114, 162]);
    assert_eq!(rgb_at(&through, 142, 28), [255; 3]);
    assert_close_in(&through, &plain, 0, [130, 12, 170, 45]);
}

// Not the oriented draw: its pop would put the frame transform back itself. The clips of the later tiles and whatever is
// drawn next depend on the restore inside the table draw.
#[test]
#[ignore = "native: needs desktop"]
fn a_table_draw_puts_the_frame_transform_back_after_every_tile() {
    let mut surface = surface();
    surface.set_tables(Some(identity()), None);
    let image = upload(surface.resources(), &picture(), 32);
    assert!(image.tiles().len() > 1);
    // Translated to (13, 13)..(109, 77) for the picture and (10, 80)..(20, 90) for the rectangle.
    let destination = RectD {
        x: 3.0,
        y: 5.0,
        width: f64::from(WIDTH),
        height: f64::from(HEIGHT),
    };
    let marker = RectD {
        x: 0.0,
        y: 72.0,
        width: 10.0,
        height: 10.0,
    };
    let white = ColorF {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let mut draw = |table| {
        frame(&mut surface, |context| {
            context.set_image_table(table).unwrap();
            context.push_transform(Matrix3x2::translation(10.0, 8.0));
            let interpolation = ImageInterpolation::HighQualityCubic;
            context.draw_image(&image, destination, None, interpolation, 1.0);
            context.fill_rectangle(marker, white);
            context.pop_transform().unwrap();
        })
    };
    let plain = draw(ImageTable::None);
    let through = draw(ImageTable::Screen);
    assert_eq!(rgb_at(&through, 15, 85), [255; 3]);
    assert_close(&through, &plain, 2);
}

#[test]
#[ignore = "native: needs desktop"]
fn a_new_table_replaces_the_one_already_drawn_with() {
    let first = table(17, |[r, g, b]| [g, b, r]);
    let second = table(17, |[r, g, b]| [b, g, r]);
    let mut surface = surface();
    let image = upload(surface.resources(), &picture(), 16384);
    for lut in [first, second] {
        surface.set_tables(Some(lut.clone()), Some(lut.clone()));
        for selected in [ImageTable::Screen, ImageTable::Proof] {
            let read = show(&mut surface, &image, selected, 1.0, 1.0);
            assert_applied(&read, &lut);
        }
    }
}
