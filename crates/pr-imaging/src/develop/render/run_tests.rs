//! The wide stage paints run by run; every byte must be the one that the same pixel gives when it goes alone through
//! [`LocalStage::apply`].

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape, Stroke};

use super::super::{DevelopTone, LensRecipe, Vignette};
use super::*;

/// Wide enough for surface detail, and no multiple of a run or of a tile.
const WIDTH: i32 = 331;
const HEIGHT: i32 = 30;

/// Slopes and grain between two black bars, so that haze removal finds a frame; `Pbgra32` with every kind of alpha.
fn picture(layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, layout).expect("allocate");
    let width = usize::try_from(WIDTH).expect("width");
    let bytes = buffer.bytes_mut().expect("bytes");
    for (index, pixel) in bytes.chunks_exact_mut(4).enumerate() {
        let (x, y) = (index % width, index / width);
        let alpha = match (layout, index % 7) {
            (PixelLayout::Pbgra32, 0) => 0,
            (PixelLayout::Pbgra32, 1..=4) => 255,
            _ => (index * 37 % 256) as u8,
        };
        for (channel, value) in pixel[..3].iter_mut().enumerate() {
            let level = if (5..25).contains(&y) {
                ((x * 2 + y * 5 + channel * 40) % 220 + index * 7919 % 36) as u8
            } else {
                0
            };
            *value = match layout {
                PixelLayout::Bgr32 => level,
                PixelLayout::Pbgra32 => premultiply(level, alpha),
            };
        }
        pixel[3] = alpha;
    }
    buffer
}

/// What `plan` makes of `src`, one pixel at a time.
fn pixel_by_pixel(src: &PixelBuffer, plan: &Plan) -> PixelBuffer {
    let cancel = CancelToken::none();
    let planes = plan.analyses(src, false, &cancel).expect("planes");
    let stages = planes.stages(plan, None);
    let painter = plan.painter(Some(&stages)).expect("painter");
    let lut = plan.wide.as_ref().expect("a wide stage");
    let nothing = |_: usize, _: usize, _: &mut [u8], _: SourceRun| {};
    let mut out = geometry::reshape(src, plan.rect, plan.shape, plan.warp, &nothing, &cancel).expect("reshape");
    let (layout, width) = (out.layout(), usize::try_from(out.width()).expect("width"));
    for (index, pixel) in out.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let (x, y, alpha) = (index % width, index / width, pixel[3]);
        let mixed = layout == PixelLayout::Pbgra32 && alpha != 255;
        if mixed && alpha == 0 {
            continue;
        }
        let at = plan.positions.run(0, y);
        let (across, down) = at.at(x);
        let mut bgr = [pixel[0], pixel[1], pixel[2]];
        if mixed {
            bgr = bgr.map(|value| unpremultiply(value, alpha));
        }
        let toned = lut.apply(stages.apply(across, down, bgr.map(wide_of)));
        let place = Place { x, y, left: 0, at: &at };
        bgr = finished(painter, place, toned);
        if mixed {
            bgr = bgr.map(|value| premultiply(value, alpha));
        }
        pixel[..3].copy_from_slice(&bgr);
    }
    out
}

/// Everything that moves pixels, and nothing.
fn shapes() -> Vec<Look> {
    let turned = |turns, straighten| Look {
        geometry: Geometry {
            turns,
            straighten,
            ..Geometry::default()
        },
        ..Look::default()
    };
    let cropped = |turns| Look {
        crop: Some(CropRecipe {
            size: 700,
            offset_x: 300,
            offset_y: -400,
            ..CropRecipe::default()
        }),
        ..turned(turns, 0)
    };
    let bent = Look {
        lens: LensRecipe {
            distortion: 60,
            ..LensRecipe::default()
        },
        ..Look::default()
    };
    vec![
        Look::default(),
        cropped(0),
        turned(1, 0),
        cropped(2),
        turned(3, 0),
        turned(0, 250),
        bent,
    ]
}

/// Asserts that both ways give the same bytes with `value` in every shape and layout.
fn assert_runs_are_pixels(name: &str, value: impl Fn(&mut Look)) {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let src = picture(layout);
        for mut look in shapes() {
            look.tone.exposure = 30;
            look.tone.temperature = -20;
            value(&mut look);
            let plan = Plan::of(&src, &look, RenderScale::FULL, true).expect("plan");
            let expected = pixel_by_pixel(&src, &plan);

            let actual = render_plan(&src, &plan, None, &CancelToken::none())
                .expect("render")
                .expect("a picture");

            assert!(
                actual.bytes().expect("bytes") == expected.bytes().expect("bytes"),
                "{name} {layout:?} {look:?}"
            );
        }
    }
}

#[test]
fn a_run_with_presence_is_its_pixels() {
    for (clarity, dehaze, texture) in [
        (60, 0, 0),
        (-60, 0, 0),
        (0, 70, 0),
        (0, -70, 0),
        (0, 0, 80),
        (0, 0, -80),
        (50, 40, -30),
    ] {
        assert_runs_are_pixels(&format!("{clarity} {dehaze} {texture}"), |look| {
            look.develop.presence = Presence {
                clarity,
                dehaze,
                texture,
            };
        });
    }
}

#[test]
fn a_run_with_masks_corner_light_and_the_stages_after_the_tone_is_its_pixels() {
    let point = |x: i32, y: i32| Point { x, y };
    let brush = Stroke {
        radius: 9_000,
        hardness: 30,
        flow: 80,
        erase: false,
        points: vec![point(10_000, 30_000), point(60_000, 70_000)],
    };
    let shapes = [
        Shape::Linear {
            from: point(20_000, 0),
            to: point(70_000, 90_000),
        },
        Shape::Radial {
            center: point(50_000, 50_000),
            rx: 20_000,
            ry: 4_000,
            angle: 1_500,
            feather: 60,
        },
        Shape::Brush {
            strokes: vec![Arc::new(brush)],
        },
    ];
    let masks: Vec<Arc<Mask>> = shapes
        .into_iter()
        .zip([(120, 0), (0, 60), (-90, 40)])
        .map(|(shape, (exposure, saturation))| {
            Arc::new(Mask {
                on: true,
                invert: saturation == 60,
                shape,
                range: None,
                tone: MaskTone {
                    exposure,
                    saturation,
                    ..MaskTone::default()
                },
            })
        })
        .collect();
    let locals = Arc::new(Locals {
        masks,
        ..Locals::default()
    });
    assert_runs_are_pixels("all", |look| {
        look.locals = Some(Arc::clone(&locals));
        look.lens.falloff = 80;
        look.develop = DevelopTone {
            vibrance: 30,
            vignette: Vignette {
                amount: -50,
                ..Vignette::default()
            },
            presence: Presence {
                dehaze: 30,
                ..Presence::default()
            },
            ..DevelopTone::default()
        };
    });
}
