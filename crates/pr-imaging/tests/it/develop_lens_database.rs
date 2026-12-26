//! The profile of the lens database in a render (Rust-only).

use pr_core::lens::{LensDatabase, PhotoLens};
use pr_imaging::develop::render::render_look;
use pr_imaging::develop::{CropRecipe, DatabaseProfile, Geometry, LensProfile, LensRecipe, Look, RawRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const WIDTH: i32 = 601;
const HEIGHT: i32 = 801;

fn image(width: i32, height: i32, pixel: impl Fn(i32, i32) -> u8) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, to) in (0..width).zip(row.chunks_exact_mut(4)) {
            let value = pixel(x, y);
            to.copy_from_slice(&[value, value, value, 255]);
        }
    }
    buffer
}

fn columns() -> PixelBuffer {
    image(WIDTH, HEIGHT, |x, _| u8::try_from(x / 4).expect("a byte"))
}

fn at(buffer: &PixelBuffer, x: i32, y: i32) -> [u8; 3] {
    let row = buffer.get_row(y).expect("row");
    let start = usize::try_from(x).expect("column") * 4;
    [row[start], row[start + 1], row[start + 2]]
}

/// The profile of a lens calibrated with `calibration` on a 4:3 frame at the camera's own crop factor, so a photo
/// radius `r` is `5/3 r` in the unit of distortion and colour edges and `r` for vignetting.
fn profile(calibration: &str) -> DatabaseProfile {
    let mut database = LensDatabase::default();
    database
        .add_document(&format!(
            r#"<lensdatabase><lens><maker>Acme</maker><model>Zoom</model><mount>Acme A</mount><cropfactor>1.5</cropfactor>
            <aspect-ratio>4:3</aspect-ratio><calibration>{calibration}</calibration></lens></lensdatabase>"#
        ))
        .expect("a readable document");
    let photo = PhotoLens {
        focal_length: Some(20.0),
        aperture: Some(4.0),
        ..PhotoLens::default()
    };
    DatabaseProfile(database.lenses()[0].profile(1.5, &photo).expect("a profile"))
}

const BARREL: &str = r#"<distortion model="poly3" focal="20" k1="-0.02"/>"#;
const PINCUSHION: &str = r#"<distortion model="poly3" focal="20" k1="0.02"/>"#;

/// A look that has the database switch on and `calibration` as the answer for its photo.
fn with(calibration: &str) -> Look {
    Look {
        lens: LensRecipe {
            database: 1,
            ..LensRecipe::default()
        },
        database: Some(profile(calibration)),
        ..Look::default()
    }
}

fn rendered(src: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(src, look).expect("render").expect("a new picture")
}

fn assert_near(actual: f64, expected: f64, within: f64) {
    assert!((actual - expected).abs() <= within, "{actual} for {expected}");
}

fn assert_point(actual: (f64, f64), expected: (f64, f64), within: f64) {
    assert_near(actual.0, expected.0, within);
    assert_near(actual.1, expected.1, within);
}

#[test]
fn without_the_switch_or_beside_the_file_profile_the_database_leaves_every_byte() {
    let source = columns();
    let off = Look {
        lens: LensRecipe::default(),
        ..with(BARREL)
    };
    assert!(!off.asks_database() && off.database_profile().is_none() && !off.reshapes());
    assert!(render_look(&source, &off).expect("render").is_none());

    // The profile inside the file goes before the database, usable or not.
    let file = Look {
        raw: RawRecipe {
            source: 1,
            profile: 1,
            ..RawRecipe::default()
        },
        profile: Some(std::sync::Arc::new(LensProfile {
            warp: Some([[1.0, -0.1, 0.0, 0.0]; 3]),
            vignette: None,
            vignette_after_warp: false,
        })),
        ..with(PINCUSHION)
    };
    assert!(file.database_profile().is_none());
    let alone = Look {
        lens: LensRecipe::default(),
        database: None,
        ..file.clone()
    };
    assert_eq!(
        rendered(&source, &file).bytes().expect("bytes"),
        rendered(&source, &alone).bytes().expect("bytes")
    );
}

#[test]
fn the_distortion_gives_the_captured_place_of_each_corrected_pixel() {
    for (calibration, expected) in [(BARREL, (450.924_1, 601.232_2)), (PINCUSHION, (444.310_7, 592.414_3))] {
        let look = with(calibration);
        assert!(look.reshapes());
        assert_eq!(look.size(WIDTH, HEIGHT), (WIDTH, HEIGHT));

        let from = look.source_point(450.0, 600.0, WIDTH, HEIGHT);

        assert_point(from, expected, 1e-3);
        assert_point(look.shown_point(from.0, from.1, WIDTH, HEIGHT), (450.0, 600.0), 1e-6);
        // What is rendered there is what lies at that place of the photo.
        let source = image(WIDTH, HEIGHT, |x, y| u8::try_from(x / 4 + y / 8).expect("a byte"));
        let shown = rendered(&source, &look);
        for (x, y) in [(450, 600), (20, 30), (580, 400), (300, 780)] {
            let (from_x, from_y) = look.source_point(f64::from(x), f64::from(y), WIDTH, HEIGHT);
            assert_near(f64::from(at(&shown, x, y)[1]), from_x / 4.0 + from_y / 8.0, 2.0);
        }
    }
}

#[test]
fn no_corner_of_the_corrected_picture_is_empty() {
    for calibration in [BARREL, PINCUSHION] {
        let look = with(calibration);
        for (x, y) in [
            (0, 0),
            (600, 0),
            (0, 800),
            (600, 800),
            (0, 400),
            (300, 0),
            (600, 400),
            (300, 800),
        ] {
            let (from_x, from_y) = look.source_point(f64::from(x), f64::from(y), WIDTH, HEIGHT);
            assert!((-0.05..=600.05).contains(&from_x), "({x}, {y}): {from_x}");
            assert!((-0.05..=800.05).contains(&from_y), "({x}, {y}): {from_y}");
        }
    }
}

#[test]
fn the_database_profile_comes_before_the_manual_values_in_one_map() {
    let database = with(BARREL);
    let manual = Look {
        lens: LensRecipe {
            distortion: 40,
            ..LensRecipe::default()
        },
        ..Look::default()
    };
    let both = Look {
        lens: LensRecipe {
            distortion: 40,
            database: 1,
            ..LensRecipe::default()
        },
        ..database.clone()
    };

    for (x, y) in [(10.0, 20.0), (450.0, 600.0), (590.0, 400.0)] {
        let (between_x, between_y) = manual.source_point(x, y, WIDTH, HEIGHT);
        let expected = database.source_point(between_x, between_y, WIDTH, HEIGHT);
        let from = both.source_point(x, y, WIDTH, HEIGHT);
        assert_point(from, expected, 1e-4);
        assert_point(both.shown_point(from.0, from.1, WIDTH, HEIGHT), (x, y), 1e-6);
    }
}

#[test]
fn a_point_map_places_every_position_as_the_single_calls_do() {
    let mut look = with(&format!(
        r#"{BARREL}<tca model="linear" focal="20" kr="1.01" kb="0.99"/>"#
    ));
    look.lens.distortion = 40;
    look.geometry = Geometry {
        turns: 1,
        straighten: 300,
        ..Geometry::default()
    };
    look.crop = Some(CropRecipe {
        size: 700,
        offset_x: 300,
        ..CropRecipe::default()
    });

    for (width, height) in [(WIDTH, HEIGHT), (0, HEIGHT), (WIDTH, -1)] {
        let map = look.point_map(width, height);
        for (x, y) in [(0.0, 0.0), (10.25, 33.75), (150.0, 420.0), (600.0, 800.0)] {
            assert_eq!(map.source(x, y), look.source_point(x, y, width, height));
            assert_eq!(map.shown(x, y), look.shown_point(x, y, width, height));
        }
    }
    let map = look.point_map(WIDTH, HEIGHT);
    let from = map.source(150.0, 220.0);
    assert_ne!(from, (150.0, 220.0));
    assert_point(map.shown(from.0, from.1), (150.0, 220.0), 1e-6);
}

#[test]
fn a_reduced_copy_is_bent_the_same_way() {
    let look = with(PINCUSHION);

    let full = look.source_point(450.0, 600.0, WIDTH, HEIGHT);
    let reduced = look.source_point(225.0, 300.0, 301, 401);

    assert_point((reduced.0 * 2.0, reduced.1 * 2.0), full, 0.5);
}

#[test]
fn red_and_blue_are_moved_from_green() {
    let look = with(r#"<tca model="linear" focal="20" kr="1.1" kb="0.9"/>"#);
    assert!(look.reshapes());

    let [blue, green, red] = at(&rendered(&columns(), &look), 450, 400);

    // The frame is zoomed by 1 / 1.1 so that red stays inside: green comes from 436.4, red from 450, blue from 422.7.
    assert_near(f64::from(green), 108.75, 1.0);
    assert_near(f64::from(red), 112.0, 1.0);
    assert_near(f64::from(blue), 105.25, 1.0);
}

#[test]
fn the_corner_light_of_the_database_lifts_the_corners() {
    // At r^2 = 0.99721 of the corner the light is 1 - 0.3 r^2, so it is multiplied by 1.427.
    let look = with(r#"<vignetting model="pa" focal="20" aperture="4" distance="1000" k1="-0.3" k2="0" k3="0"/>"#);
    assert!(!look.reshapes());

    let shown = rendered(&image(WIDTH, HEIGHT, |_, _| 100), &look);

    assert_near(f64::from(at(&shown, 300, 400)[1]), 100.0, 1.0);
    assert_near(f64::from(at(&shown, 0, 0)[1]), 118.0, 1.0);
}
