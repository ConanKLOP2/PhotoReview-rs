//! Matching a photo's EXIF texts to a camera and lens (Rust-only): the name rules on hand-written documents and real
//! names as cameras write them against the shipped database.

use pr_core::lens::{LensAnswer, LensDatabase, PhotoLens};

use crate::lens_database::shipped;

/// A camera "Acme One" (crop 1.5, mount "Acme A" that also takes "Old"), a compact "Acme Mini" and `lenses`.
fn acme(lenses: &str) -> LensDatabase {
    let mut database = LensDatabase::default();
    database
        .add_document(&format!(
            r#"<lensdatabase>
                <mount><name>Acme A</name><compat>Old</compat></mount>
                <camera><maker>Acme</maker><model>Acme One</model><mount>Acme A</mount><cropfactor>1.5</cropfactor></camera>
                <camera><maker>Acme</maker><model>Acme Mini</model><mount>acmeMini</mount><cropfactor>5</cropfactor></camera>
                {lenses}
            </lensdatabase>"#
        ))
        .expect("a readable document");
    database
}

fn lens(model: &str, mount: &str, crop: &str, rest: &str) -> String {
    format!(
        r#"<lens><maker>Acme</maker><model>{model}</model><mount>{mount}</mount><cropfactor>{crop}</cropfactor>{rest}
        <calibration><distortion model="poly3" focal="50" k1="0.01"/></calibration></lens>"#
    )
}

fn ask(database: &LensDatabase, camera: &str, written: &str) -> LensAnswer {
    database.answer(&PhotoLens {
        camera_maker: Some("Acme"),
        camera_model: Some(camera),
        lens: Some(written),
        focal_length: Some(50.0),
        aperture: Some(2.0),
        distance: None,
    })
}

fn found(answer: LensAnswer) -> (String, f64) {
    match answer {
        LensAnswer::Found(found) => (found.name, found.calibration_crop),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_name_is_compared_without_case_spaces_punctuation_maker_and_f_forms() {
    let database = acme(&lens("Acme XY 50mm f/2.0 II", "Acme A", "1.5", ""));
    for written in [
        "XY50mm F2 II",
        "acme xy 1:2 50 MkII",
        "ACME XY 50mm f/2.00 II",
        "XY 50 2 II",
    ] {
        assert_eq!(
            found(ask(&database, "ACME ONE", written)).0,
            "Acme XY 50mm f/2.0 II",
            "{written}"
        );
    }
    // Another generation, another aperture, another focal length, no number at all.
    for written in [
        "XY 50mm f/2",
        "XY 50mm f/2 III",
        "XY 50mm f/1.8 II",
        "XY 55mm f/2 II",
        "XY II",
    ] {
        assert_eq!(ask(&database, "Acme One", written), LensAnswer::NoLens, "{written}");
    }
}

#[test]
fn a_shorter_name_matches_only_when_no_telling_word_is_missing_in_the_entry() {
    let database = acme(&lens("Acme Digital XY 50mm f/2 Pro", "Acme A", "1.5", ""));
    assert_eq!(
        found(ask(&database, "Acme One", "XY 50mm f/2")).0,
        "Acme Digital XY 50mm f/2 Pro"
    );
    assert_eq!(ask(&database, "Acme One", "XY 50mm f/2 ZZ"), LensAnswer::NoLens);
    let database = acme(&lens("XY 50mm f/2", "Acme A", "1.5", ""));
    assert_eq!(found(ask(&database, "Acme One", "XY 50mm f/2 ED")).0, "XY 50mm f/2");
    assert_eq!(ask(&database, "Acme One", "XY 50mm f/2 VR"), LensAnswer::NoLens);
    assert_eq!(
        ask(&database, "Acme One", "50mm f/2"),
        LensAnswer::NoLens,
        "numbers alone name no lens"
    );
}

#[test]
fn several_equally_good_entries_are_ambiguous() {
    let database = acme(&format!(
        "{}{}",
        lens("XY Red 50mm f/2", "Acme A", "1.5", ""),
        lens("XY Blue 50mm f/2", "Acme A", "1.5", "")
    ));
    let both = LensAnswer::Ambiguous(vec!["XY Blue 50mm f/2".to_owned(), "XY Red 50mm f/2".to_owned()]);
    assert_eq!(ask(&database, "Acme One", "XY 50mm f/2"), both);
    assert_eq!(ask(&database, "Acme One", "50mm f/2"), both);
    assert_eq!(
        found(ask(&database, "Acme One", "XY Red 50mm f/2")).0,
        "XY Red 50mm f/2"
    );
}

#[test]
fn a_lens_must_sit_on_the_mount_or_on_one_the_mount_takes() {
    let database = acme(&lens("XY 50mm f/2", "Old", "1.5", ""));
    assert_eq!(found(ask(&database, "Acme One", "XY 50mm f/2")).0, "XY 50mm f/2");
    let database = acme(&lens("XY 50mm f/2", "Other", "1.5", ""));
    assert_eq!(ask(&database, "Acme One", "XY 50mm f/2"), LensAnswer::NoLens);
    assert_eq!(ask(&database, "Acme Two", "XY 50mm f/2"), LensAnswer::NoCamera);
}

#[test]
fn a_compact_takes_its_own_lens_without_a_name() {
    let database = acme(&format!(
        "{}{}",
        lens("Mini &amp; compatibles (Standard)", "acmeMini", "5", ""),
        lens("Mini &amp; compatibles, with a converter", "acmeMini", "5", "")
    ));
    for written in ["", "LENS 9mm"] {
        assert_eq!(
            found(ask(&database, "Mini", written)).0,
            "Mini & compatibles (Standard)"
        );
    }
    assert_eq!(ask(&database, "Acme One", ""), LensAnswer::NoLens);
}

#[test]
fn the_largest_calibration_crop_not_above_the_cameras_is_used() {
    let database = acme(&format!(
        "{}{}{}",
        lens("XY 50mm f/2", "Acme A", "1.0", ""),
        lens("XY 50mm f/2", "Acme A", "1.534", ""),
        lens("XY 50mm f/2", "Acme A", "2", "")
    ));
    let (_, crop) = found(ask(&database, "Acme One", "XY 50mm f/2"));
    assert!((crop - 1.534).abs() < 1e-6, "{crop}");
}

#[test]
fn a_calibration_of_a_smaller_sensor_and_a_fisheye_are_refused_with_the_reason() {
    let database = acme(&lens("XY 50mm f/2", "Acme A", "2", ""));
    assert_eq!(
        ask(&database, "Acme One", "XY 50mm f/2"),
        LensAnswer::SmallerSensor {
            name: "XY 50mm f/2".to_owned(),
            calibrated_crop: 2.0,
            camera_crop: 1.5,
        }
    );
    let database = acme(&lens("XY 50mm f/2", "Acme A", "1.5", "<type>fisheye</type>"));
    assert_eq!(
        ask(&database, "Acme One", "XY 50mm f/2"),
        LensAnswer::NotRectilinear {
            name: "XY 50mm f/2".to_owned(),
            kind: "fisheye".to_owned(),
        }
    );
}

#[test]
fn numbers_alone_are_no_exact_match_unless_the_maker_is_written() {
    let database = acme(&lens("Acme 50mm f/2", "Acme A", "1.5", ""));
    assert_eq!(ask(&database, "Acme One", "50mm f/2"), LensAnswer::NoLens);
    assert_eq!(found(ask(&database, "Acme One", "Acme 50mm f/2")).0, "Acme 50mm f/2");
}

#[test]
fn a_model_code_tells_lenses_apart_and_a_year_code_does_not() {
    let database = acme(&lens("E 50mm f/2 A056", "Acme A", "1.5", ""));
    assert_eq!(
        found(ask(&database, "Acme One", "E 50mm f/2 A056")).0,
        "E 50mm f/2 A056"
    );
    assert_eq!(ask(&database, "Acme One", "E 50mm f/2 A065"), LensAnswer::NoLens);
    let database = acme(&lens("E 50mm f/2", "Acme A", "1.5", ""));
    assert_eq!(found(ask(&database, "Acme One", "E 50mm f/2 013")).0, "E 50mm f/2");
    // A code that no entry carries says nothing against an entry without one.
    assert_eq!(found(ask(&database, "Acme One", "E 50mm f/2 A065")).0, "E 50mm f/2");
    // The entry that carries it is the lens, although the camera does not write its "G2".
    let database = acme(&format!(
        "{}{}",
        lens("E 50mm f/2", "Acme A", "1.5", ""),
        lens("E 50mm f/2 G2 A065", "Acme A", "1.5", "")
    ));
    assert_eq!(
        found(ask(&database, "Acme One", "E 50mm f/2 A065")).0,
        "E 50mm f/2 G2 A065"
    );
    assert_eq!(found(ask(&database, "Acme One", "E 50mm f/2")).0, "E 50mm f/2");
    assert_eq!(
        found(ask(&database, "Acme One", "E 50mm f/2 G2")).0,
        "E 50mm f/2 G2 A065"
    );
}

#[test]
fn two_stated_sigma_lines_must_be_the_same() {
    let database = acme(&lens("XY 50mm f/2 | C", "Acme A", "1.5", ""));
    for written in ["XY 50mm f/2", "XY 50mm f/2 | Contemporary 016", "XY 50mm f/2 [C]"] {
        assert_eq!(
            found(ask(&database, "Acme One", written)).0,
            "XY 50mm f/2 | C",
            "{written}"
        );
    }
    for written in ["XY 50mm f/2 | Sports 014", "XY 50mm f/2 | A", "XY 50mm f/2 [S]"] {
        assert_eq!(ask(&database, "Acme One", written), LensAnswer::NoLens, "{written}");
    }
}

#[test]
fn a_stabiliser_that_the_camera_does_not_write_is_another_lens() {
    let database = acme(&lens("XY 50mm f/2 IS", "Acme A", "1.5", ""));
    assert_eq!(ask(&database, "Acme One", "XY 50mm f/2"), LensAnswer::NoLens);
    assert_eq!(found(ask(&database, "Acme One", "XY 50mm f/2 IS")).0, "XY 50mm f/2 IS");
    let database = acme(&lens("XY 50mm f/2 OIS", "Acme A", "1.5", ""));
    assert_eq!(found(ask(&database, "Acme One", "XY 50mm f/2")).0, "XY 50mm f/2 OIS");
}

#[test]
fn entries_that_show_one_name_are_one_lens() {
    let shown = r#"<model lang="en">XY 50mm f/2 G</model>"#;
    let database = acme(&format!(
        "{}{}",
        lens("XY 50mm f/2 G 176", "Acme A", "1.5", shown),
        lens("XY 50mm f/2 G", "Acme A", "1.0", shown)
    ));
    let (name, crop) = found(ask(&database, "Acme One", "XY 50mm f/2 G"));
    assert_eq!(name, "XY 50mm f/2 G");
    assert!((crop - 1.5).abs() < 1e-6, "{crop}");
}

#[test]
fn a_part_that_only_a_smaller_crop_entry_has_is_taken_from_it() {
    let entry = |crop: &str, calibration: &str| {
        format!(
            r#"<lens><maker>Acme</maker><model>XY 50mm f/2</model><mount>Acme A</mount><cropfactor>{crop}</cropfactor>
            <calibration>{calibration}</calibration></lens>"#
        )
    };
    let database = acme(&format!(
        "{}{}",
        entry(
            "1.0",
            r#"<distortion model="poly3" focal="50" k1="0.05"/>
            <tca model="linear" focal="50" kr="1.001" kb="0.999"/>
            <vignetting model="pa" focal="50" aperture="2" distance="10" k1="-0.1" k2="0" k3="0"/>"#
        ),
        entry("1.5", r#"<distortion model="poly3" focal="50" k1="0.01"/>"#)
    ));
    let LensAnswer::Found(found) = ask(&database, "Acme One", "XY 50mm f/2") else {
        panic!("not found");
    };
    assert!((found.calibration_crop - 1.5).abs() < 1e-6);
    assert!(found.profile.has_distortion() && found.profile.has_colour_edges() && found.profile.has_vignetting());
    // The distortion stays the one of the nearer entry: at the centre 1 - k1.
    assert!((found.profile.distortion(0.0) - 0.99).abs() < 1e-6);
    assert!((found.profile.red(0.5) - 1.001).abs() < 1e-6);
}

#[test]
fn a_real_name_of_numbers_only_is_not_taken_for_a_lens_that_has_no_word() {
    let answer = shipped().answer(&PhotoLens {
        camera_maker: Some("NIKON CORPORATION"),
        camera_model: Some("NIKON D750"),
        lens: Some("50.0 mm f/1.8"),
        focal_length: Some(50.0),
        aperture: Some(4.0),
        distance: None,
    });
    let LensAnswer::Ambiguous(names) = answer else {
        panic!("{answer:?}");
    };
    assert!(names.iter().any(|name| name == "Nikkor AF-S 50mm f/1.8G"), "{names:?}");
}

/// What a row of the table expects.
enum Want {
    Found(&'static str),
    Ambiguous(&'static str),
    NoLens,
    NoCalibration,
    NotRectilinear,
}

#[test]
fn real_names_of_common_cameras_find_their_entry_or_say_why_not() {
    use Want::{Ambiguous, Found, NoCalibration, NoLens, NotRectilinear};
    const CANON: &str = "Canon";
    const NIKON: &str = "NIKON CORPORATION";
    const RICOH: &str = "RICOH IMAGING COMPANY, LTD.";
    let rows: &[(&str, &str, &str, f64, Want)] = &[
        (
            CANON,
            "Canon EOS 5D Mark III",
            "EF24-70mm f/2.8L II USM",
            35.0,
            Found("Canon EF 24-70mm f/2.8L II USM"),
        ),
        (
            CANON,
            "Canon EOS 80D",
            "EF-S18-55mm f/3.5-5.6 IS STM",
            24.0,
            Found("Canon EF-S 18-55mm f/3.5-5.6 IS STM"),
        ),
        (
            CANON,
            "Canon EOS R6",
            "RF24-105mm F4 L IS USM",
            50.0,
            Found("Canon RF 24-105mm F4L IS USM"),
        ),
        (
            CANON,
            "Canon EOS 5D Mark IV",
            "EF50mm f/1.8 STM",
            50.0,
            Found("Canon EF 50mm f/1.8 STM"),
        ),
        (
            CANON,
            "Canon EOS R",
            "RF50mm F1.8 STM",
            50.0,
            Found("Canon RF 50mm F1.8 STM"),
        ),
        (
            CANON,
            "Canon EOS 6D",
            "EF24-105mm f/4L IS USM",
            70.0,
            Found("Canon EF 24-105mm f/4L IS USM"),
        ),
        (
            CANON,
            "Canon EOS 80D",
            "18-35mm F1.8 DC HSM | Art 013",
            24.0,
            Found("Sigma 18-35mm f/1.8 DC HSM [A]"),
        ),
        (
            NIKON,
            "NIKON D750",
            "AF-S Nikkor 24-70mm f/2.8G ED",
            35.0,
            Found("Nikkor AF-S 24-70mm f/2.8G ED"),
        ),
        (
            NIKON,
            "NIKON D3500",
            "AF-P DX Nikkor 18-55mm f/3.5-5.6G VR",
            30.0,
            Found("Nikkor AF-P 18-55mm f/3.5-5.6G DX VR"),
        ),
        (
            NIKON,
            "NIKON Z 6",
            "NIKKOR Z 24-70mm f/4 S",
            35.0,
            Found("Nikkor Z 24-70mm f/4 S"),
        ),
        (
            NIKON,
            "NIKON Z 6_2",
            "NIKKOR Z 50mm f/1.8 S",
            50.0,
            Found("Nikkor Z 50mm f/1.8 S"),
        ),
        // A name of numbers only fits several lenses.
        (
            NIKON,
            "NIKON D750",
            "24.0-70.0 mm f/2.8",
            35.0,
            Ambiguous("Nikkor AF-S 24-70mm f/2.8G ED"),
        ),
        (
            "SONY",
            "ILCE-7M3",
            "FE 28-70mm F3.5-5.6 OSS",
            40.0,
            Found("FE 28-70mm f/3.5-5.6 OSS"),
        ),
        (
            "SONY",
            "ILCE-6000",
            "E PZ 16-50mm F3.5-5.6 OSS",
            16.0,
            Found("E 16-50mm f/3.5-5.6 OSS PZ (Vers. I/II)"),
        ),
        ("SONY", "ILCE-7M3", "FE 85mm F1.8", 85.0, Found("FE 85mm f/1.8")),
        (
            "SONY",
            "ILCE-7M4",
            "FE 24-70mm F2.8 GM II",
            50.0,
            Found("FE 24-70mm f/2.8 GM II"),
        ),
        (
            "SONY",
            "ILCE-6400",
            "E 18-135mm F3.5-5.6 OSS",
            18.0,
            Found("E 18-135mm f/3.5-5.6 OSS"),
        ),
        (
            "SONY",
            "ILCE-7M3",
            "E 28-75mm F2.8-2.8",
            28.0,
            Found("Tamron E 28-75mm F2.8-2.8"),
        ),
        (
            "SONY",
            "ILCE-6000",
            "30mm F1.4 DC DN | Contemporary 016",
            30.0,
            Found("30mm f/1.4 DC DN"),
        ),
        (
            "FUJIFILM",
            "X-T3",
            "XF18-55mmF2.8-4 R LM OIS",
            18.0,
            Found("XF 18-55mm f/2.8-4 R LM OIS"),
        ),
        ("FUJIFILM", "X-T30", "XF35mmF1.4 R", 35.0, Found("XF 35mm f/1.4 R")),
        ("FUJIFILM", "X100V", "", 23.0, Found("X100V & compatibles")),
        (
            "OLYMPUS CORPORATION",
            "E-M10MarkII",
            "OLYMPUS M.14-42mm F3.5-5.6 EZ",
            14.0,
            Found("Olympus M.Zuiko Digital ED 14-42mm f/3.5-5.6 EZ"),
        ),
        (
            "OLYMPUS IMAGING CORP.",
            "E-M5MarkII",
            "OLYMPUS M.12-40mm F2.8",
            25.0,
            Found("Olympus M.Zuiko Digital ED 12-40mm f/2.8 Pro"),
        ),
        (
            "Panasonic",
            "DC-GH5",
            "LUMIX G VARIO 12-60/F3.5-5.6",
            12.0,
            Found("Lumix G Vario 12-60mm f/3.5-5.6 Asph. Power OIS"),
        ),
        (
            "Panasonic",
            "DMC-GX80",
            "LUMIX G 25/F1.7",
            25.0,
            Found("Lumix G 25mm f/1.7 Asph."),
        ),
        (
            RICOH,
            "PENTAX K-70",
            "smc PENTAX-DA 18-135mm F3.5-5.6 ED AL [IF] DC WR",
            18.0,
            Found("smc Pentax-DA 18-135mm f/3.5-5.6 ED AL IF DC WR"),
        ),
        (
            RICOH,
            "PENTAX K-70",
            "smc PENTAX-DA 50mm F1.8",
            50.0,
            Found("smc Pentax-DA 50mm f/1.8"),
        ),
        (
            RICOH,
            "RICOH GR III",
            "GR LENS 18.3mm F2.8",
            18.3,
            Found("Ricoh GR III & compatibles + GW-4"),
        ),
        (
            "SONY",
            "DSC-RX100",
            "",
            10.4,
            Found("DSC-RX100 & compatibles (Standard)"),
        ),
        (
            CANON,
            "Canon PowerShot G7 X",
            "8.8-36.8 mm",
            8.8,
            Found("Canon G7 X & compatibles"),
        ),
        (
            "Apple",
            "iPhone XS",
            "iPhone XS back camera 4.25mm f/1.8",
            4.25,
            Found("iPhone XS back camera 4.25mm f/1.8 & compatibles"),
        ),
        // Not matched: the second lens of a phone is listed under a camera model the phone does not write.
        (
            "Apple",
            "iPhone XS",
            "iPhone XS back camera 6mm f/2.4",
            6.0,
            NoCalibration,
        ),
        // An APS-C lens cannot sit on a full-frame body in the database.
        (
            CANON,
            "Canon EOS 5D Mark III",
            "EF-S18-55mm f/3.5-5.6 IS STM",
            24.0,
            NoLens,
        ),
        ("GoPro", "HERO4 Black", "", 3.0, NotRectilinear),
        // One lens stored under two model names.
        (
            NIKON,
            "NIKON D750",
            "AF-S Nikkor 50mm f/1.8G",
            50.0,
            Found("Nikkor AF-S 50mm f/1.8G"),
        ),
        // Model codes tell the Tamron generations apart.
        (
            "SONY",
            "ILCE-7M3",
            "E 70-180mm F2.8 A056",
            100.0,
            Found("Tamron 70-180mm f/2.8 Di III VXD A056"),
        ),
        (
            "SONY",
            "ILCE-7M3",
            "E 70-180mm F2.8 A065",
            100.0,
            Found("Tamron 70-180mm f/2.8 Di III VC VXD G2"),
        ),
        ("SONY", "ILCE-7M3", "E 28-75mm F2.8 A063", 28.0, NoLens),
        // A code that only one side states does not hide the lens.
        (
            CANON,
            "Canon EOS 6D",
            "TAMRON SP 70-200mm F/2.8 Di VC USD G2 A025",
            100.0,
            Found("Tamron SP 70-200mm F/2.8 Di VC USD G2"),
        ),
        (
            CANON,
            "Canon EOS 6D",
            "TAMRON SP 24-70mm F/2.8 Di VC USD A007",
            35.0,
            Found("Tamron SP 24-70mm f/2.8 Di VC USD"),
        ),
        (
            CANON,
            "Canon EOS 6D",
            "TAMRON SP 24-70mm F/2.8 Di VC USD G2",
            35.0,
            Found("Tamron SP 24-70mm F/2.8 Di VC USD G2 (A032)"),
        ),
        // Only the Contemporary and the stabilised lens are in the database.
        (
            CANON,
            "Canon EOS 80D",
            "150-600mm F5-6.3 DG OS HSM | Sports 014",
            300.0,
            NoLens,
        ),
        (CANON, "Canon EOS 80D", "EF75-300mm f/4-5.6", 100.0, NoLens),
    ];
    let database = shipped();
    let mut wrong = Vec::new();
    for (maker, model, written, focal, want) in rows {
        let answer = database.answer(&PhotoLens {
            camera_maker: Some(maker),
            camera_model: Some(model),
            lens: (!written.is_empty()).then_some(*written),
            focal_length: Some(*focal),
            aperture: Some(4.0),
            distance: None,
        });
        let right = match (want, &answer) {
            (Found(name), LensAnswer::Found(found)) => found.name == *name,
            (Ambiguous(name), LensAnswer::Ambiguous(names)) => names.len() == 7 && names.iter().any(|one| one == name),
            (NoLens, LensAnswer::NoLens)
            | (NoCalibration, LensAnswer::NoCalibrationAtFocal { .. })
            | (NotRectilinear, LensAnswer::NotRectilinear { .. }) => true,
            _ => false,
        };
        if !right {
            wrong.push(format!("{model} | {written}: {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
