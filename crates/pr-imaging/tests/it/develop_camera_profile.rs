//! Tests for `pr_imaging::develop::camera_profile` (Rust-only feature): there is no C# test to port. Every profile is
//! synthetic and built here.

use pr_core::camera_profile::{CameraProfile, matches_camera};
use pr_imaging::develop::Look;
use pr_imaging::develop::camera_profile::{MAX_PROFILE_BYTES, ProfileError, ProfileTransform, read_profile};
use pr_imaging::develop::raw_base::{RawBaseError, RawRecipe, make_base, make_profiled_base, make_profiled_base16};
use pr_imaging::raw_linear::{CameraTag, LinearImage};

type Matrix = [[f64; 3]; 3];

/// XYZ D65 to linear sRGB: a camera with this colour matrix sees linear sRGB.
const SRGB_CAMERA: Matrix = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266_0, 1.876_010_8, 0.041_556_0],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];
/// Another camera: the rows of the first scaled.
const OTHER_CAMERA: Matrix = [
    [2.916_408_8, -1.383_424_7, -0.448_678_3],
    [-0.969_266_0, 1.876_010_8, 0.041_556_0],
    [0.044_514_7, -0.163_220_7, 0.845_780_2],
];
/// Linear ProPhoto to XYZ D50.
const PROPHOTO_TO_XYZ: Matrix = [
    [0.797_674_9, 0.135_191_7, 0.031_353_4],
    [0.288_040_2, 0.711_874_1, 0.000_085_7],
    [0.0, 0.0, 0.825_210_0],
];
/// The camera neutral of [`SRGB_CAMERA`] under illuminant A and under D65.
const NEUTRAL_A: [f64; 3] = [1.0, 0.447_705_1, 0.126_449_6];
const NEUTRAL_D65: [f64; 3] = [1.0, 1.0, 1.0];
/// The sample of the linear value 0.5.
const HALF: u16 = 32_768;

const ASCII: u16 = 2;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const SRATIONAL: u16 = 10;
const FLOAT: u16 = 11;

/// A `.dcp` file in the making.
struct Dcp {
    little: bool,
    entries: Vec<(u16, u16, u32, Vec<u8>)>,
}

impl Dcp {
    fn new() -> Self {
        Self {
            little: true,
            entries: Vec::new(),
        }
    }

    /// A profile with one colour matrix, for D65.
    fn camera(matrix: Matrix) -> Self {
        Self::new().matrix(50721, matrix).short(50778, 21)
    }

    fn u16_bytes(&self, value: u16) -> [u8; 2] {
        if self.little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    }

    fn u32_bytes(&self, value: u32) -> [u8; 4] {
        if self.little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    }

    fn entry(mut self, tag: u16, field_type: u16, count: usize, value: Vec<u8>) -> Self {
        self.entries.push((tag, field_type, count as u32, value));
        self
    }

    fn text(self, tag: u16, text: &str) -> Self {
        let mut value = text.as_bytes().to_vec();
        value.push(0);
        let count = value.len();
        self.entry(tag, ASCII, count, value)
    }

    fn short(self, tag: u16, value: u16) -> Self {
        let bytes = self.u16_bytes(value).to_vec();
        self.entry(tag, SHORT, 1, bytes)
    }

    fn longs(self, tag: u16, values: &[u32]) -> Self {
        let bytes = values.iter().flat_map(|&value| self.u32_bytes(value)).collect();
        self.entry(tag, LONG, values.len(), bytes)
    }

    fn fractions(self, tag: u16, values: &[f64]) -> Self {
        let bytes = values
            .iter()
            .flat_map(|&value| {
                let top = (value * 10_000_000.0).round() as i32;
                [self.u32_bytes(top as u32), self.u32_bytes(10_000_000)].concat()
            })
            .collect();
        self.entry(tag, SRATIONAL, values.len(), bytes)
    }

    fn matrix(self, tag: u16, matrix: Matrix) -> Self {
        self.fractions(tag, matrix.as_flattened())
    }

    fn floats(self, tag: u16, values: &[f32]) -> Self {
        let bytes = values
            .iter()
            .flat_map(|value| self.u32_bytes(value.to_bits()))
            .collect();
        self.entry(tag, FLOAT, values.len(), bytes)
    }

    fn build(&self) -> Vec<u8> {
        let mut file = if self.little {
            b"IIRC".to_vec()
        } else {
            b"MMCR".to_vec()
        };
        file.extend(self.u32_bytes(8));
        file.extend(self.u16_bytes(self.entries.len() as u16));
        let mut data_at = 8 + 2 + 12 * self.entries.len() + 4;
        let mut data = Vec::new();
        for (tag, field_type, count, value) in &self.entries {
            file.extend(self.u16_bytes(*tag));
            file.extend(self.u16_bytes(*field_type));
            file.extend(self.u32_bytes(*count));
            if value.len() <= 4 {
                let mut inline = value.clone();
                inline.resize(4, 0);
                file.extend(inline);
            } else {
                file.extend(self.u32_bytes(data_at as u32));
                data_at += value.len();
                data.extend_from_slice(value);
            }
        }
        file.extend([0; 4]);
        file.extend(data);
        file
    }

    fn read(&self) -> CameraProfile {
        read_profile(&self.build()).expect("profile")
    }
}

/// The entries of a table of `count` points that change nothing.
fn unchanged(count: usize) -> Vec<f32> {
    [0.0, 1.0, 1.0].repeat(count)
}

/// A table of one value division that scales every value by `factor`.
fn value_table(factor: f32) -> Vec<f32> {
    [0.0, 1.0, factor].repeat(12)
}

fn transform(profile: &CameraProfile, neutral: [f64; 3]) -> ProfileTransform {
    ProfileTransform::new(profile, neutral, 0.0).expect("transform")
}

/// The grey level of the 8-bit base of the camera grey `sample`.
fn grey(transform: &ProfileTransform, sample: u16) -> u8 {
    let [blue, green, red, alpha] = transform.bgrx([sample; 3], 1.0);
    assert_eq!(alpha, 255);
    assert!(
        blue.abs_diff(green) <= 1 && red.abs_diff(green) <= 1,
        "not grey: {red} {green} {blue}"
    );
    green
}

fn close(got: u8, want: u8, tolerance: u8) {
    assert!(got.abs_diff(want) <= tolerance, "{got} is not {want}");
}

const COLOURS: [[u16; 3]; 6] = [
    [11_796, 11_796, 11_796],
    [40_000, 20_000, 5_000],
    [3_000, 50_000, 60_000],
    [65_535, 65_535, 65_535],
    [900, 700, 500],
    [HALF, 0, HALF],
];

#[test]
fn the_fields_of_a_profile_are_read_in_both_byte_orders() {
    for little in [true, false] {
        let mut file = Dcp {
            little,
            entries: Vec::new(),
        }
        .text(50708, "Maker Model 1")
        .text(50936, "Standard")
        .text(50942, "Nobody")
        .longs(50941, &[3])
        .short(50778, 17)
        .short(50779, 21)
        .matrix(50721, OTHER_CAMERA)
        .matrix(50722, SRGB_CAMERA)
        .matrix(50964, PROPHOTO_TO_XYZ)
        .longs(50937, &[6, 2, 1])
        .floats(50938, &unchanged(12))
        .longs(50981, &[1, 2, 2])
        .floats(50982, &unchanged(4))
        .longs(51108, &[1])
        .floats(50940, &[0.0, 0.0, 1.0, 1.0])
        .fractions(51109, &[-0.5]);
        // An unknown tag is ignored.
        file = file.short(40_000, 7);

        let profile = file.read();

        assert_eq!(profile.unique_camera_model, "Maker Model 1");
        assert_eq!(profile.name, "Standard");
        assert_eq!(profile.copyright, "Nobody");
        assert_eq!(profile.embed_policy, 3);
        assert_eq!((profile.illuminant1, profile.illuminant2), (17, 21));
        assert!((profile.color_matrix1[0][0] - 2.916_408_8).abs() < 1e-6);
        assert!((profile.color_matrix1[0][1] + 1.383_424_7).abs() < 1e-6);
        assert!(profile.color_matrix2.is_some() && profile.forward_matrix1.is_some());
        assert!(profile.forward_matrix2.is_none() && profile.hue_sat_map2.is_none());
        let hue_sat = profile.hue_sat_map1.expect("hue table");
        assert_eq!((hue_sat.hue_divisions, hue_sat.saturation_divisions), (6, 2));
        assert_eq!(hue_sat.entries.len(), 12);
        assert!(!hue_sat.srgb_value);
        let look = profile.look_table.expect("look table");
        assert_eq!((look.value_divisions, look.srgb_value), (2, true));
        assert_eq!(profile.tone_curve, [[0.0, 0.0], [1.0, 1.0]]);
        assert!((profile.baseline_exposure_offset + 0.5).abs() < 1e-9);
    }
}

#[test]
fn a_matrix_only_profile_of_an_srgb_camera_equals_the_srgb_path() {
    let profile = Dcp::camera(SRGB_CAMERA).read();
    let transform = transform(&profile, NEUTRAL_D65);
    let recipe = RawRecipe {
        source: 1,
        ..RawRecipe::default()
    };

    for colour in COLOURS {
        let image = LinearImage {
            width: 1,
            height: 1,
            rgb: colour.to_vec(),
            scale: 1.0,
        };
        let base = make_base(&image, &recipe, 1).expect("base");
        let want = base.bytes().expect("bytes");
        for (got, &want) in transform.bgrx(colour, 1.0).into_iter().zip(want) {
            close(got, want, 1);
        }
    }
}

#[test]
fn identity_tables_and_a_straight_curve_change_nothing() {
    let plain = Dcp::camera(SRGB_CAMERA).read();
    let tables = Dcp::camera(SRGB_CAMERA)
        .longs(50937, &[6, 3, 4])
        .floats(50938, &unchanged(72))
        .longs(51107, &[1])
        .longs(50981, &[6, 2, 1])
        .floats(50982, &unchanged(12))
        .floats(50940, &[0.0, 0.0, 1.0, 1.0])
        .read();
    let (plain, tables) = (transform(&plain, NEUTRAL_D65), transform(&tables, NEUTRAL_D65));

    for colour in COLOURS {
        for (with, without) in tables.rgb16(colour, 1.0).into_iter().zip(plain.rgb16(colour, 1.0)) {
            assert!(with.abs_diff(without) <= 16, "{colour:?}: {with} {without}");
        }
    }
}

#[test]
fn a_neutral_stays_neutral_at_two_temperatures() {
    let by_colour_matrix = Dcp::new()
        .short(50778, 17)
        .short(50779, 21)
        .matrix(50721, OTHER_CAMERA)
        .matrix(50722, SRGB_CAMERA)
        .read();
    let by_forward_matrix = Dcp::camera(SRGB_CAMERA).matrix(50964, PROPHOTO_TO_XYZ).read();

    for neutral in [[0.5, 1.0, 0.6], [0.8, 1.0, 0.45]] {
        for profile in [&by_colour_matrix, &by_forward_matrix] {
            let transform = transform(profile, neutral);
            for sample in [500, 11_796, HALF, u16::MAX] {
                grey(&transform, sample);
            }
            close(grey(&transform, HALF), 180, 1);
        }
    }
}

#[test]
fn a_forward_matrix_replaces_the_colour_matrix() {
    let forward = transform(
        &Dcp::camera(SRGB_CAMERA).matrix(50964, PROPHOTO_TO_XYZ).read(),
        NEUTRAL_D65,
    );

    let cases = [([HALF, 0, 0], [0, 0, 255]), ([0, HALF, 0], [0, 200, 0])];
    for (colour, want) in cases {
        for (got, want) in forward.bgrx(colour, 1.0).into_iter().zip(want) {
            close(got, want, 1);
        }
    }
}

#[test]
fn a_look_table_is_applied_in_the_encoding_it_names() {
    let linear = Dcp::camera(SRGB_CAMERA)
        .longs(50981, &[6, 2, 1])
        .floats(50982, &value_table(0.5))
        .read();
    // Two value divisions, so the sRGB encoding of the value axis counts.
    let encoded = Dcp::camera(SRGB_CAMERA)
        .longs(50981, &[6, 2, 2])
        .floats(50982, &[value_table(0.5), value_table(0.5)].concat())
        .longs(51108, &[1])
        .read();

    close(grey(&transform(&linear, NEUTRAL_D65), HALF), 125, 1);
    close(grey(&transform(&encoded, NEUTRAL_D65), HALF), 79, 1);
}

#[test]
fn the_temperature_of_the_neutral_picks_the_table_of_its_illuminant() {
    let profile = Dcp::camera(SRGB_CAMERA)
        .short(50779, 17)
        .matrix(50722, SRGB_CAMERA)
        .longs(50937, &[6, 2, 1])
        // Illuminant 1 is D65 and keeps the values, illuminant 2 is A and halves them.
        .floats(50938, &value_table(1.0))
        .floats(50939, &value_table(0.5))
        .read();
    let daylight = transform(&profile, NEUTRAL_D65);
    let tungsten = transform(&profile, NEUTRAL_A);

    assert!((daylight.temperature() - 6503.0).abs() < 10.0, "{daylight:?}");
    assert!((tungsten.temperature() - 2857.0).abs() < 10.0, "{tungsten:?}");
    close(grey(&daylight, HALF), 180, 1);
    close(grey(&tungsten, HALF), 125, 2);
}

#[test]
fn a_hue_table_turns_one_hue_only() {
    // Six hues of 60 degrees; only the one at red is turned by 60 degrees.
    let mut entries = unchanged(12);
    entries[0] = 60.0;
    entries[3] = 60.0;
    let plain = transform(&Dcp::camera(SRGB_CAMERA).read(), NEUTRAL_D65);
    let turned = transform(
        &Dcp::camera(SRGB_CAMERA)
            .longs(50937, &[6, 2, 1])
            .floats(50938, &entries)
            .read(),
        NEUTRAL_D65,
    );

    let red = turned.bgrx([HALF, 0, 0], 1.0);
    let before = plain.bgrx([HALF, 0, 0], 1.0);
    assert!(red[1] > before[1] + 80 && red[2] < before[2], "{before:?} {red:?}");
    for colour in [[0, HALF, 0], [0, 0, HALF]] {
        for (got, want) in turned.bgrx(colour, 1.0).into_iter().zip(plain.bgrx(colour, 1.0)) {
            close(got, want, 1);
        }
    }
}

#[test]
fn the_tone_curve_and_the_exposure_offset_are_applied() {
    let curved = Dcp::camera(SRGB_CAMERA)
        .floats(50940, &[0.0, 0.0, 0.5, 0.25, 1.0, 1.0])
        .read();
    let darker = Dcp::camera(SRGB_CAMERA).fractions(51109, &[-1.0]).read();

    close(grey(&transform(&curved, NEUTRAL_D65), HALF), 125, 1);
    close(grey(&transform(&darker, NEUTRAL_D65), HALF), 125, 1);
    let lifted = ProfileTransform::new(&darker, NEUTRAL_D65, 1.0).expect("transform");
    close(grey(&lifted, HALF), 180, 1);
}

#[test]
fn a_neutral_that_is_not_positive_is_refused() {
    let profile = Dcp::camera(SRGB_CAMERA).read();

    for neutral in [[0.0, 1.0, 1.0], [1.0, -1.0, 1.0], [1.0, 1.0, f64::NAN]] {
        let got = ProfileTransform::new(&profile, neutral, 0.0).map(|_| ());
        assert_eq!(got, Err(ProfileError::InvalidNeutral));
    }
    let flat = Dcp::camera([[1.0; 3]; 3]).read();
    let got = ProfileTransform::new(&flat, NEUTRAL_D65, 0.0).map(|_| ());
    assert_eq!(got, Err(ProfileError::UnusableMatrix));
}

fn full_profile() -> Vec<u8> {
    Dcp::camera(SRGB_CAMERA)
        .text(50708, "Maker Model 1")
        .longs(50937, &[6, 2, 1])
        .floats(50938, &unchanged(12))
        .floats(50940, &[0.0, 0.0, 1.0, 1.0])
        .build()
}

#[test]
fn cut_and_hostile_files_are_errors() {
    let file = full_profile();
    assert!(read_profile(&file).is_ok());

    for length in 0..file.len() {
        assert!(read_profile(&file[..length]).is_err(), "cut at {length}");
    }
    // Any damaged byte gives a result, never a panic.
    for at in 0..file.len() {
        let mut damaged = file.clone();
        damaged[at] ^= 0xFF;
        let _ = read_profile(&damaged);
    }
    let mut tiff = file.clone();
    tiff[2] = 42;
    tiff[3] = 0;
    assert_eq!(read_profile(&tiff), Err(ProfileError::NotAProfile));
    let huge = vec![0; MAX_PROFILE_BYTES + 1];
    assert_eq!(read_profile(&huge), Err(ProfileError::TooLarge));
}

#[test]
fn broken_data_of_a_known_tag_is_an_error() {
    let camera = || Dcp::camera(SRGB_CAMERA);
    let broken = [
        // No colour matrix.
        Dcp::new().short(50778, 21),
        // Four colours.
        Dcp::new().fractions(50721, &[1.0; 12]),
        // Table sizes beyond the limit, and one that overflows.
        camera().longs(50937, &[91, 30, 30]).floats(50938, &unchanged(1)),
        camera()
            .longs(50937, &[u32::MAX, u32::MAX, u32::MAX])
            .floats(50938, &unchanged(1)),
        // A table shorter than its sizes, without sizes, or with no number in it.
        camera().longs(50937, &[6, 2, 1]).floats(50938, &unchanged(11)),
        camera().floats(50938, &unchanged(12)),
        camera().longs(50937, &[1, 2, 1]).floats(50938, &[f32::NAN; 6]),
        // A curve that goes back, and one that stops early.
        camera().floats(50940, &[0.0, 0.0, 0.6, 0.5, 0.4, 0.7, 1.0, 1.0]),
        camera().floats(50940, &[0.0, 0.0, 0.5, 1.0]),
    ];

    for (case, file) in broken.iter().enumerate() {
        let got = read_profile(&file.build());
        assert!(matches!(got, Err(ProfileError::Broken(_))), "case {case}: {got:?}");
    }
}

#[test]
fn the_camera_of_the_profile_is_compared_with_the_usual_spellings() {
    let profile = |name: &str| Dcp::camera(SRGB_CAMERA).text(50708, name).read();
    let same = [
        ("Canon EOS 5D", "Canon", "Canon EOS 5D"),
        ("Nikon D850", "NIKON CORPORATION", "NIKON D850"),
        ("Sony ILCE-7M3", "SONY", "ILCE-7M3"),
        ("Fujifilm X-T3", "FUJIFILM", "X-T3"),
        ("Olympus E-M5", "OLYMPUS IMAGING CORP.", "E-M5"),
    ];
    for (name, make, model) in same {
        assert_eq!(matches_camera(&profile(name), make, model), Ok(()), "{name}");
    }

    let refused = matches_camera(&profile("Nikon D850"), "NIKON CORPORATION", "NIKON D810").expect_err("other");
    assert_eq!(refused.profile_camera, "Nikon D850");
    assert_eq!(refused.photo_camera, "NIKON CORPORATION NIKON D810");
    assert!(matches_camera(&profile("Sony ILCE-7M3"), "Canon", "ILCE-7M3").is_err());
    assert!(matches_camera(&profile("Sony ILCE-7M3"), "SONY", "").is_err());
    assert!(matches_camera(&Dcp::camera(SRGB_CAMERA).read(), "SONY", "ILCE-7M3").is_err());
}

#[test]
fn a_profiled_base_of_an_srgb_camera_equals_the_base_without_a_profile() {
    let profile = Dcp::camera(SRGB_CAMERA).text(50708, "Maker Model 1").read();
    let camera = CameraTag {
        multipliers: [1.0; 3],
        make: "Maker".to_owned(),
        model: "Model 1".to_owned(),
    };
    // A camera match goes through the same shoulder on both paths.
    let recipe = RawRecipe {
        source: 1,
        exposure: 50,
        temperature: 20,
        rendering: 1,
        base_exposure: Some(120),
        ..RawRecipe::default()
    };
    let image = LinearImage {
        width: 6,
        height: 1,
        rgb: COLOURS.concat(),
        scale: 1.0,
    };

    let plain = make_base(&image, &recipe, 6).expect("base");
    let profiled = make_profiled_base(&image, &camera, &recipe, &profile, 6).expect("profiled");
    for (&got, &want) in profiled
        .bytes()
        .expect("bytes")
        .iter()
        .zip(plain.bytes().expect("bytes"))
    {
        close(got, want, 2);
    }
    let look = Look {
        raw: recipe,
        ..Look::default()
    };
    let deep = make_profiled_base16(image.clone(), &camera, &look, &profile).expect("16 bit");
    assert_eq!((deep.width(), deep.height()), (6, 1));

    let other = CameraTag {
        model: "Model 2".to_owned(),
        ..camera
    };
    assert!(matches!(
        make_profiled_base(&image, &other, &recipe, &profile, 6),
        Err(RawBaseError::Camera(_))
    ));
}
