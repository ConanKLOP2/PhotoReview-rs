//! The display tables and the profile list, with profiles made in code.

use std::ffi::OsString;

use lcms2::{CIExyY, CIExyYTRIPLE, GlobalContext, Profile, ToneCurve};
use pr_colour::profiles::{ColourSpace, MAX_PROFILE_BYTES, ProfileClass, inspect, list, read};
use pr_colour::{ColourError, ProofSpec, WARNING_RGB, build_proof, build_screen};
use pr_core::settings::colour_settings::RenderingIntent;
use pr_imaging::display_lut::DisplayLut;
use pr_test_support::TempRoot;

fn xy(x: f64, y: f64) -> CIExyY {
    CIExyY { x, y, Y: 1.0 }
}

fn rgb_profile(red: CIExyY, green: CIExyY, blue: CIExyY, curve: &ToneCurve) -> Vec<u8> {
    let primaries = CIExyYTRIPLE {
        Red: red,
        Green: green,
        Blue: blue,
    };
    let profile = Profile::new_rgb(&xy(0.3127, 0.3290), &primaries, &[curve, curve, curve]).expect("rgb profile");
    profile.icc().expect("bytes")
}

fn srgb() -> Vec<u8> {
    Profile::new_srgb().icc().expect("bytes")
}

/// Display P3 primaries: wider than sRGB.
fn wide() -> Vec<u8> {
    rgb_profile(
        xy(0.680, 0.320),
        xy(0.265, 0.690),
        xy(0.150, 0.060),
        &ToneCurve::new(2.2),
    )
}

/// Primaries well inside sRGB.
fn narrow() -> Vec<u8> {
    rgb_profile(xy(0.50, 0.33), xy(0.32, 0.48), xy(0.20, 0.16), &ToneCurve::new(2.2))
}

/// sRGB primaries whose black still gives 2 % of the light of white.
fn raised_black() -> Vec<u8> {
    let table: Vec<u16> = (0..256)
        .map(|i| {
            let light = 0.02 + 0.98 * (f64::from(i) / 255.0).powf(2.2);
            (light * 65535.0).round() as u16
        })
        .collect();
    rgb_profile(
        xy(0.64, 0.33),
        xy(0.30, 0.60),
        xy(0.15, 0.06),
        &ToneCurve::new_tabulated(&table),
    )
}

fn grey() -> Vec<u8> {
    let profile = Profile::new_gray(&xy(0.3127, 0.3290), &ToneCurve::new(2.2)).expect("grey profile");
    profile.icc().expect("bytes")
}

fn abstract_lab() -> Vec<u8> {
    let profile = Profile::new_lab4_context(GlobalContext::new(), &xy(0.3457, 0.3585)).expect("lab profile");
    profile.icc().expect("bytes")
}

fn words(values: &[u16]) -> impl Iterator<Item = u8> + '_ {
    values.iter().flat_map(|value| value.to_be_bytes())
}

/// An XYZ number in the fixed point of ICC.
fn fixed(value: f64) -> [u8; 4] {
    ((value * 65536.0).round() as i32).to_be_bytes()
}

/// A 16-bit table element: input curves, a cube of two points per axis, straight output curves.
fn mft2(inputs: u8, outputs: u8, curves: &[u16], cube: &[u16]) -> Vec<u8> {
    let mut tag = b"mft2\0\0\0\0".to_vec();
    tag.extend([inputs, outputs, 2, 0]);
    // The matrix, unused for these spaces.
    tag.extend(
        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
            .into_iter()
            .flat_map(fixed),
    );
    let entries = (curves.len() / usize::from(inputs)) as u16;
    tag.extend(words(&[entries, 2]));
    tag.extend(words(curves));
    tag.extend(words(cube));
    tag.extend(words(&[0, u16::MAX].repeat(usize::from(outputs))));
    tag
}

/// A CMYK printer with black ink only, on yellowish paper: no ink is L* 100 of the paper, full black L* 20.
fn cmyk() -> Vec<u8> {
    // The 16-bit Lab of version 2 profiles.
    let lightness = |l: f64| (l / 100.0 * f64::from(0xFF00_u16)).round() as u16;
    let zero = 0x8000;

    let straight = [0, u16::MAX].repeat(4);
    let lab: Vec<u16> = (0..16)
        .flat_map(|node| [lightness(if node % 2 == 0 { 100.0 } else { 20.0 }), zero, zero])
        .collect();
    let to_lab = mft2(4, 3, &straight, &lab);

    // The black ink is linear in L* from 20 to 100, and full below.
    let mut curves: Vec<u16> = (0..256)
        .map(|i| {
            let l = f64::from(i) / 255.0 * f64::from(u16::MAX) / f64::from(0xFF00_u16) * 100.0;
            (((l - 20.0) / 80.0).clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16
        })
        .collect();
    for _ in 0..2 {
        curves.extend((0..256).map(|i| i * 257));
    }
    let inks: Vec<u16> = (0..8)
        .flat_map(|node| [0, 0, 0, if node < 4 { u16::MAX } else { 0 }])
        .collect();
    let to_inks = mft2(3, 4, &curves, &inks);

    let mut paper = b"XYZ \0\0\0\0".to_vec();
    paper.extend([0.75, 0.78, 0.55].into_iter().flat_map(fixed));

    let tags = [(b"wtpt", paper), (b"A2B0", to_lab), (b"B2A0", to_inks)];
    let mut data = vec![0; 128];
    data[8..12].copy_from_slice(&0x0210_0000_u32.to_be_bytes());
    data[12..24].copy_from_slice(b"prtrCMYKLab ");
    data[36..40].copy_from_slice(b"acsp");
    for (at, value) in [0.9642, 1.0, 0.8249].into_iter().enumerate() {
        data[68 + 4 * at..72 + 4 * at].copy_from_slice(&fixed(value));
    }
    data.extend((tags.len() as u32).to_be_bytes());
    let mut offset = data.len() + 12 * tags.len();
    for (signature, tag) in &tags {
        data.extend(*signature);
        data.extend((offset as u32).to_be_bytes());
        data.extend((tag.len() as u32).to_be_bytes());
        offset += tag.len().next_multiple_of(4);
    }
    for (_, tag) in &tags {
        data.extend(tag);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    let size = (data.len() as u32).to_be_bytes();
    data[0..4].copy_from_slice(&size);
    data
}

/// Where the data of the tag `signature` starts.
fn tag_start(data: &[u8], signature: &[u8; 4]) -> usize {
    let number = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().expect("four bytes")) as usize;
    let entry = (0..number(128))
        .map(|entry| 132 + entry * 12)
        .find(|&at| &data[at..at + 4] == signature)
        .expect("tag");
    number(entry + 4)
}

fn spec(profile: Vec<u8>) -> ProofSpec {
    ProofSpec {
        profile,
        intent: RenderingIntent::Relative,
        black_point: true,
        simulate_paper: false,
        warn_gamut: false,
    }
}

/// The R, G, B of the point `(r, g, b)`.
fn node(lut: &DisplayLut, r: usize, g: usize, b: usize) -> [u8; 3] {
    let at = ((b * lut.size() + g) * lut.size() + r) * 4;
    let bgra = lut.bgra();
    [bgra[at + 2], bgra[at + 1], bgra[at]]
}

fn assert_identity(lut: &DisplayLut) {
    let last = lut.size() - 1;
    let level = |i: usize| ((i * 255 + last / 2) / last) as u8;
    for b in 0..=last {
        for g in 0..=last {
            for r in 0..=last {
                let out = node(lut, r, g, b);
                for (value, wanted) in out.into_iter().zip([level(r), level(g), level(b)]) {
                    assert!(value.abs_diff(wanted) <= 1, "point {r},{g},{b} gives {out:?}");
                }
            }
        }
    }
}

#[test]
fn screen_without_profile_or_with_srgb_needs_no_table() {
    assert!(build_screen(None).expect("none").is_none());
    assert!(build_screen(Some(&srgb())).expect("srgb").is_none());
}

#[test]
fn screen_wide_monitor_lowers_saturation_numbers() {
    let lut = build_screen(Some(&wide())).expect("wide").expect("a table");
    assert_eq!(lut.size(), 33);
    let red = lut.apply([255, 0, 0]);
    assert!(red[0] < 245 && red[1] > 30 && red[2] > 15, "{red:?}");
    let grey = lut.apply([128, 128, 128]);
    assert!(grey.iter().all(|&value| value.abs_diff(128) <= 3), "{grey:?}");
}

#[test]
fn screen_monitor_that_is_not_rgb_is_refused() {
    assert!(matches!(build_screen(Some(&grey())), Err(ColourError::WrongSpace)));
}

#[test]
fn proof_of_srgb_keeps_every_colour() {
    let lut = build_proof(&spec(srgb()), None).expect("proof");
    assert_eq!(lut.size(), 33);
    assert_identity(&lut);
}

#[test]
fn proof_of_srgb_ends_in_the_monitor_profile() {
    let screen = build_screen(Some(&wide())).expect("screen").expect("a table");
    let proof = build_proof(&spec(srgb()), Some(&wide())).expect("proof");
    assert_eq!(proof.size(), screen.size());
    for (a, b) in proof.bgra().iter().zip(screen.bgra().iter()) {
        assert!(a.abs_diff(*b) <= 2, "{a} and {b}");
    }
}

#[test]
fn proof_black_point_changes_the_dark_end() {
    let with = build_proof(&spec(raised_black()), None).expect("with");
    let without = build_proof(
        &ProofSpec {
            black_point: false,
            ..spec(raised_black())
        },
        None,
    )
    .expect("without");
    let with = node(&with, 4, 4, 4)[0];
    let without = node(&without, 4, 4, 4)[0];
    assert!((24..=40).contains(&with), "{with}");
    assert!(without <= 6, "{without}");
}

#[test]
fn proof_gamut_warning_marks_what_a_narrow_target_cannot_show() {
    let lut = build_proof(
        &ProofSpec {
            warn_gamut: true,
            ..spec(narrow())
        },
        None,
    )
    .expect("proof");
    assert_eq!(lut.size(), 65);
    assert_eq!(node(&lut, 64, 0, 0), WARNING_RGB);
    assert_eq!(node(&lut, 0, 64, 0), WARNING_RGB);
    assert_ne!(node(&lut, 32, 32, 32), WARNING_RGB);
}

#[test]
fn proof_gamut_warning_marks_nothing_for_srgb() {
    let lut = build_proof(
        &ProofSpec {
            warn_gamut: true,
            ..spec(srgb())
        },
        None,
    )
    .expect("proof");
    assert_identity(&lut);
}

#[test]
fn proof_gamut_warning_does_not_count_the_black_of_the_target() {
    let warned = |profile, black_point| {
        build_proof(
            &ProofSpec {
                warn_gamut: true,
                black_point,
                ..spec(profile)
            },
            None,
        )
        .expect("proof")
    };
    for profile in [raised_black(), cmyk()] {
        let lut = warned(profile.clone(), true);
        assert_ne!(node(&lut, 0, 0, 0), WARNING_RGB);
        assert_ne!(node(&lut, 4, 4, 4), WARNING_RGB);
        // Without compensation the proof clips those shadows, so they are marked.
        let lut = warned(profile, false);
        assert_eq!(node(&lut, 0, 0, 0), WARNING_RGB);
        assert_eq!(node(&lut, 4, 4, 4), WARNING_RGB);
    }
}

#[test]
fn proof_on_a_cmyk_target_goes_through_its_inks() {
    let lut = build_proof(&spec(cmyk()), None).expect("proof");
    assert!(node(&lut, 0, 0, 0).iter().all(|&value| value <= 3));
    assert!(node(&lut, 32, 32, 32).iter().all(|&value| value >= 252));
    // Only black ink: red keeps its lightness and loses its colour.
    let red = node(&lut, 32, 0, 0);
    assert!(red.iter().all(|&value| value.abs_diff(130) <= 4), "{red:?}");
}

#[test]
fn proof_uses_the_chosen_intent() {
    let absolute = ProofSpec {
        intent: RenderingIntent::Absolute,
        ..spec(cmyk())
    };
    let relative = node(&build_proof(&spec(cmyk()), None).expect("relative"), 16, 16, 16)[0];
    let absolute = node(&build_proof(&absolute, None).expect("absolute"), 16, 16, 16)[0];
    assert!(relative.abs_diff(128) <= 3, "{relative}");
    // Measured against the darker paper, the same grey needs less ink.
    assert!(absolute.abs_diff(137) <= 3, "{absolute}");
}

#[test]
fn proof_simulates_the_paper_only_when_asked() {
    let paper = ProofSpec {
        simulate_paper: true,
        ..spec(cmyk())
    };
    let lut = build_proof(&paper, None).expect("paper");
    let [r, g, b] = node(&lut, 32, 32, 32);
    assert!(
        r.abs_diff(234) <= 4 && g.abs_diff(228) <= 4 && b.abs_diff(211) <= 4,
        "{r} {g} {b}"
    );
    let black = node(&lut, 0, 0, 0);
    assert!(black.iter().all(|&value| (32..=52).contains(&value)), "{black:?}");
}

#[test]
fn proof_on_a_grey_target_is_grey() {
    let lut = build_proof(&spec(grey()), None).expect("proof");
    let [r, g, b] = node(&lut, 32, 0, 0);
    assert!(r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2, "{r} {g} {b}");
}

#[test]
fn garbage_and_cut_profiles_fail() {
    let whole = srgb();
    let cut = whole[..whole.len() / 2].to_vec();
    for bad in [Vec::new(), vec![1, 2, 3], vec![0x55; 4096], cut] {
        assert!(matches!(build_screen(Some(&bad)), Err(ColourError::Damaged)));
        assert!(matches!(build_proof(&spec(bad), None), Err(ColourError::Damaged)));
    }
}

#[test]
fn class_and_colour_space_outside_the_known_values_are_refused() {
    for junk in [*b"XXXX", [0; 4]] {
        let mut space = srgb();
        space[16..20].copy_from_slice(&junk);
        assert!(matches!(build_screen(Some(&space)), Err(ColourError::WrongSpace)));
        let mut class = srgb();
        class[12..16].copy_from_slice(&junk);
        assert!(matches!(build_screen(Some(&class)), Err(ColourError::WrongClass)));
    }
}

#[test]
fn description_with_surrogates_is_read_without_a_panic() {
    let root = TempRoot::new("colour-description");
    // The first UTF-16 units of the first record of the `mluc` description, "sRGB built-in".
    let patched = |units: &[u16]| {
        let mut data = srgb();
        let tag = tag_start(&data, b"desc");
        assert_eq!(&data[tag..tag + 4], b"mluc");
        let text = tag + u32::from_be_bytes(data[tag + 24..tag + 28].try_into().expect("offset")) as usize;
        for (at, byte) in words(units).enumerate() {
            data[text + at] = byte;
        }
        std::fs::write(root.join("p.icc"), data).expect("write");
        inspect(&root.join("p.icc")).expect("profile").name
    };
    assert_eq!(patched(&[0xD800]), "\u{FFFD}RGB built-in");
    assert_eq!(patched(&[0xD83D, 0xDE00]), "\u{1F600}GB built-in");
    // Nothing left before the terminator: the file name.
    assert_eq!(patched(&[0]), "p");
}

#[test]
fn description_of_a_version_2_profile_is_read() {
    let root = TempRoot::new("colour-description-v2");
    let mut profile = Profile::new_srgb();
    profile.set_version(2.1);
    std::fs::write(root.join("p.icc"), profile.icc().expect("bytes")).expect("write");
    assert_eq!(inspect(&root.join("p.icc")).expect("profile").name, "sRGB built-in");
}

#[test]
fn list_gives_usable_profiles_and_the_reason_for_the_others() {
    let root = TempRoot::new("colour-profiles");
    let whole = srgb();
    std::fs::write(root.join("a.icc"), &whole).expect("write");
    std::fs::write(root.join("b.ICM"), grey()).expect("write");
    std::fs::write(root.join("c.icc"), &whole[..200]).expect("write");
    std::fs::write(root.join("d.icc"), abstract_lab()).expect("write");
    std::fs::File::create(root.join("e.icc"))
        .and_then(|file| file.set_len(MAX_PROFILE_BYTES + 1))
        .expect("large file");
    std::fs::write(root.join("notes.txt"), "not a profile").expect("write");

    let found = list(root.path()).expect("list");

    let names: Vec<_> = found
        .profiles
        .iter()
        .map(|p| (p.path.file_name().expect("name").to_owned(), p.class, p.space))
        .collect();
    assert_eq!(
        names,
        [
            (OsString::from("a.icc"), ProfileClass::Display, ColourSpace::Rgb),
            (OsString::from("b.ICM"), ProfileClass::Display, ColourSpace::Grey),
        ]
    );
    assert!(found.profiles[0].name.contains("sRGB"), "{}", found.profiles[0].name);
    assert!(matches!(
        found.rejected.iter().map(|(_, error)| error).collect::<Vec<_>>()[..],
        [ColourError::Damaged, ColourError::WrongClass, ColourError::TooLarge]
    ));
    assert!(matches!(
        read(&root.join("missing.icc")),
        Err(ColourError::Unreadable(_))
    ));
    assert!(matches!(inspect(&root.join("e.icc")), Err(ColourError::TooLarge)));
}
