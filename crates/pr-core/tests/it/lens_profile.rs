//! The correction models (Rust-only) against values worked out by hand.
//!
//! The lens of these tests is calibrated on a 4:3 frame at crop factor 1.5, and the camera has the same crop, so a
//! photo radius `r` (share of the half diagonal) is `r * sqrt(1 + (4/3)^2) = r * 5/3` in the unit of distortion and
//! colour edges (half the short side), and `r` itself for vignetting (half the diagonal).

use pr_core::lens::{LensDatabase, LensProfile, PhotoLens};

fn database(calibration: &str) -> LensDatabase {
    let mut database = LensDatabase::default();
    database
        .add_document(&format!(
            r#"<lensdatabase><lens><maker>Acme</maker><model>Zoom</model><mount>Acme A</mount><cropfactor>1.5</cropfactor>
            <aspect-ratio>4:3</aspect-ratio><calibration>{calibration}</calibration></lens></lensdatabase>"#
        ))
        .expect("a readable document");
    database
}

fn shot(focal: f64, aperture: f64, distance: Option<f64>) -> PhotoLens<'static> {
    PhotoLens {
        focal_length: Some(focal),
        aperture: Some(aperture),
        distance,
        ..PhotoLens::default()
    }
}

fn profile(calibration: &str, camera_crop: f64, photo: &PhotoLens<'_>) -> Option<LensProfile> {
    database(calibration).lenses()[0].profile(camera_crop, photo)
}

fn at_twenty(calibration: &str) -> LensProfile {
    profile(calibration, 1.5, &shot(20.0, 4.0, None)).expect("a profile")
}

#[track_caller]
fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-6, "{actual} for {expected}");
}

const PTLENS: &str = r#"<distortion model="ptlens" focal="20" a="0.02" b="-0.06" c="0.01"/>"#;

#[test]
fn distortion_models_match_hand_values() {
    // At the model radius 0.5, which is the photo radius 0.3.
    // ptlens: 0.02 * 0.125 - 0.06 * 0.25 + 0.01 * 0.5 + (1 - 0.02 + 0.06 - 0.01) = 0.0025 - 0.015 + 0.005 + 1.03.
    near(at_twenty(PTLENS).distortion(0.3), 1.0225);
    // poly3: 1 - 0.04 + 0.04 * 0.25.
    let poly3 = at_twenty(r#"<distortion model="poly3" focal="20" k1="0.04"/>"#);
    near(poly3.distortion(0.3), 0.97);
    near(poly3.distortion(0.0), 0.96);
    // poly5: 1 + 0.04 * 0.25 - 0.008 * 0.0625.
    let poly5 = at_twenty(r#"<distortion model="poly5" focal="20" k1="0.04" k2="-0.008"/>"#);
    near(poly5.distortion(0.3), 1.0095);
    assert!(!poly5.has_colour_edges() && !poly5.has_vignetting());
    assert_eq!(poly5.gain(1.0), 1.0);
    assert_eq!(poly5.red(1.0), 1.0);
}

#[test]
fn colour_edge_models_match_hand_values() {
    let linear = at_twenty(r#"<tca model="linear" focal="20" kr="1.001" kb="0.999"/>"#);
    near(linear.red(0.3), 1.001);
    near(linear.blue(0.9), 0.999);
    assert_eq!(linear.distortion(0.5), 1.0);
    // Red at the model radius 0.5: 1.0002 + 0.0004 * 0.5 - 0.0004 * 0.25; blue: 0.999 + 0.002 * 0.25.
    let poly3 =
        at_twenty(r#"<tca model="poly3" focal="20" vr="1.0002" cr="0.0004" br="-0.0004" vb="0.999" bb="0.002"/>"#);
    near(poly3.red(0.3), 1.0003);
    near(poly3.blue(0.3), 0.9995);
}

const FALLOFF: &str =
    r#"<vignetting model="pa" focal="20" aperture="4" distance="1000" k1="-0.4" k2="0.1" k3="-0.02"/>"#;

#[test]
fn vignetting_divides_by_the_calibrated_light() {
    // At r = 0.5: 1 - 0.4 * 0.25 + 0.1 * 0.0625 - 0.02 * 0.015625 = 0.9059375.
    let profile = at_twenty(FALLOFF);
    near(profile.gain(0.5), 1.0 / 0.905_937_5);
    near(profile.gain(0.0), 1.0);
    // At most 8, also when the polynomial says there is no light at all.
    let dark = at_twenty(r#"<vignetting model="pa" focal="20" aperture="4" distance="10" k1="-2" k2="0" k3="0"/>"#);
    near(dark.gain(1.0), 8.0);
}

#[test]
fn a_smaller_sensor_rescales_the_radius_by_the_crop_factors() {
    // Camera crop 3 against calibration crop 1.5: every photo radius counts half.
    let calibration = format!(r#"<distortion model="poly3" focal="20" k1="0.04"/>{FALLOFF}"#);
    let profile = profile(&calibration, 3.0, &shot(20.0, 4.0, None)).expect("a profile");
    near(profile.distortion(0.6), 0.97);
    near(profile.gain(1.0), 1.0 / 0.905_937_5);
}

#[test]
fn parameters_are_interpolated_between_focal_lengths_and_not_extrapolated() {
    let calibration = r#"<distortion model="poly3" focal="40" k1="0.04"/>
        <distortion model="poly3" focal="20" k1="0.02"/>
        <distortion model="ptlens" focal="80" a="0.02" b="-0.06" c="0.01"/>"#;
    let at = |focal: f64| profile(calibration, 1.5, &shot(focal, 4.0, None)).map(|found| found.distortion(0.3));
    let value = |focal| at(focal).expect("in range");
    // A quarter of the way from k1 = 0.02 to 0.04: k1 = 0.025, 1 - 0.025 + 0.025 * 0.25.
    near(value(25.0), 0.981_25);
    // Half way from poly3 (0.97) to ptlens (1.0225).
    near(value(60.0), 0.996_25);
    // 2 % beyond either end counts as the end.
    near(value(19.6), 0.985);
    near(value(81.6), 1.0225);
    assert_eq!(at(19.5), None);
    assert_eq!(at(82.0), None);
}

#[test]
fn a_prime_needs_no_focal_length_and_a_zoom_does() {
    let none = PhotoLens::default();
    assert!(profile(PTLENS, 1.5, &none).is_some());
    let zoom = format!(r#"{PTLENS}<distortion model="poly3" focal="40" k1="0.04"/>"#);
    assert_eq!(profile(&zoom, 1.5, &none), None);
}

#[test]
fn vignetting_is_interpolated_over_focal_length_aperture_and_distance() {
    let entry = |focal: u32, aperture: u32, distance: u32, k1: &str| {
        format!(
            r#"<vignetting model="pa" focal="{focal}" aperture="{aperture}" distance="{distance}" k1="{k1}" k2="0" k3="0"/>"#
        )
    };
    let calibration = [
        entry(20, 2, 1, "-0.8"),
        entry(20, 2, 10, "-0.6"),
        entry(20, 4, 1, "-0.4"),
        entry(20, 4, 10, "-0.2"),
        entry(40, 2, 10, "-1.0"),
    ]
    .concat();
    let gain = |focal: f64, aperture: f64, distance: Option<f64>| {
        profile(&calibration, 1.5, &shot(focal, aperture, distance))
            .expect("a profile")
            .gain(1.0)
    };
    // 1 / f = 0.375 is half way from f/4 to f/2, 1 / d = 0.55 half way from 10 m to 1 m: k1 = -0.5.
    near(gain(20.0, 1.0 / 0.375, Some(1.0 / 0.55)), 2.0);
    // Far when the photo gives no distance: k1 = -0.6 at f/2; a wider and a narrower aperture take the nearest.
    near(gain(20.0, 2.0, None), 2.5);
    near(gain(20.0, 1.4, None), 2.5);
    near(gain(20.0, 8.0, None), 1.25);
    // Half way from 20 mm (-0.6) to 40 mm (-1.0): k1 = -0.8.
    near(gain(30.0, 2.0, None), 5.0);
    let without_aperture = PhotoLens {
        focal_length: Some(20.0),
        ..PhotoLens::default()
    };
    assert_eq!(profile(&calibration, 1.5, &without_aperture), None);
}

#[test]
fn the_fill_leaves_no_empty_corner() {
    // Barrel (k1 = 0.04): the corners bind.
    let barrel = at_twenty(r#"<distortion model="poly3" focal="20" k1="0.04"/>"#);
    near(barrel.fill(4000, 3000), 0.944_230_49);
    let fill = barrel.fill(4000, 3000);
    near(fill * barrel.distortion(fill), 1.0);
    assert_eq!(barrel.monotone_limit(), 2.0);
    // Pincushion (k1 = -0.1): the middle of a long side binds, at 0.6 of the half diagonal, where the factor is 1. The
    // map turns back where 1.1 - 3 * 0.1 * (5/3)^2 r^2 = 0.
    let pincushion = at_twenty(r#"<distortion model="poly3" focal="20" k1="-0.1"/>"#);
    near(pincushion.fill(4000, 3000), 1.0);
    near(pincushion.fill(3000, 4000), 1.0);
    near(pincushion.monotone_limit(), 1.32_f64.sqrt());
    // Colour edges alone: red reaches 1.001 times as far out as green.
    let edges = at_twenty(r#"<tca model="linear" focal="20" kr="1.001" kb="0.999"/>"#);
    near(edges.fill(4000, 3000), 1.0 / 1.001);
    assert_eq!(at_twenty(FALLOFF).fill(4000, 3000), 1.0);
    assert_eq!(barrel.fill(0, 3000), 1.0);
}
