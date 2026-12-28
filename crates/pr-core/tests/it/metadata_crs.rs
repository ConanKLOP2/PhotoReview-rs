//! Tone settings of a RAW in its sidecar (`metadata::crs`). Rust-only, no C# counterpart.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Removal, RemovalMade, Shape};
use pr_core::edit::recipe::{
    Calibration, CropRecipe, Curves, DevelopTone, EditRecipe, Geometry, Grading, Grain, PointCurve, RawRecipe,
};
use pr_core::metadata::{
    BackupStore, LabelNames, LeftOut, Rating, SettingsBlock, SettingsExpected, SettingsRefusal, SettingsState,
    SidecarError, SidecarWriter, ToneSettings, WriteOutcome, XmpChange, XmpError, XmpMetadata, patch, patch_settings,
    read, settings_state, settings_target, tone_settings,
};
use pr_core::settings::metadata_settings::{MetadataSettings, MetadataSettingsFile};
use pr_test_support::FakeFileSystem;

const DATE: &str = "2026-12-26T10:00:00Z";
const IMAGE: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";

/// A sidecar with a rating and no settings, BOM and CRLF.
const PLAIN: &str = "\u{feff}<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\r
 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\r
  <rdf:Description rdf:about=\"\"\r
    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\r
    xmp:Rating=\"3\"\r
    xmp:MetadataDate=\"2026-12-26T10:00:00Z\"/>\r
 </rdf:RDF>\r
</x:xmpmeta>\r
";

fn block(settings: ToneSettings) -> SettingsBlock {
    SettingsBlock::of(&settings).expect("something to write")
}

fn exposure(value: i32) -> SettingsBlock {
    block(ToneSettings {
        exposure: value,
        ..ToneSettings::default()
    })
}

fn put(bytes: &[u8], block: Option<&SettingsBlock>) -> Vec<u8> {
    patch_settings(bytes, block, DATE).expect("patched").expect("changed")
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("utf-8")
}

#[test]
fn exposure_is_written_in_ev_and_zero_values_are_left_out() {
    let settings = ToneSettings {
        exposure: 50,
        contrast: -5,
        saturation: 7,
        ..ToneSettings::default()
    };

    let written = put(PLAIN.as_bytes(), Some(&block(settings)));
    let written = text(&written);

    for part in [
        "crs:Exposure2012=\"+0.50\"",
        "crs:Contrast2012=\"-5\"",
        "crs:Saturation=\"+7\"",
        "crs:ProcessVersion=\"11.0\"",
    ] {
        assert!(written.contains(part), "{part}: {written}");
    }
    for absent in ["Highlights2012", "Vibrance", "ToneCurve"] {
        assert!(!written.contains(absent), "{absent}: {written}");
    }
    assert!(text(&put(PLAIN.as_bytes(), Some(&exposure(-5)))).contains("crs:Exposure2012=\"-0.05\""));
    assert_eq!(SettingsBlock::of(&ToneSettings::default()), None);
}

#[test]
fn the_curve_is_written_as_its_points_on_the_scale_to_255() {
    let curve = block(ToneSettings {
        curve: [10, -20, 0],
        ..ToneSettings::default()
    });

    let written = put(PLAIN.as_bytes(), Some(&curve));

    let written = text(&written);
    let points: Vec<&str> = written
        .split("<rdf:li>")
        .skip(1)
        .filter_map(|rest| rest.split("</rdf:li>").next())
        .collect();
    assert_eq!(points, ["0, 0", "64, 67", "128, 121", "191, 191", "255, 255"]);
    assert_eq!(settings_state(written.as_bytes()), Ok(SettingsState::Ours(curve)));
}

#[test]
fn write_rewrite_and_remove_leave_every_other_byte_and_the_rating() {
    let first = block(ToneSettings {
        exposure: 50,
        curve: [10, -20, 0],
        ..ToneSettings::default()
    });

    let written = put(PLAIN.as_bytes(), Some(&first));
    assert_eq!(patch_settings(&written, Some(&first), DATE), Ok(None));
    let rewritten = put(&written, Some(&exposure(-30)));
    assert_eq!(settings_state(&rewritten), Ok(SettingsState::Ours(exposure(-30))));
    assert!(!text(&rewritten).contains("ToneCurve"));
    let removed = put(&rewritten, None);

    assert_eq!(text(&removed), PLAIN);
    assert_eq!(patch_settings(PLAIN.as_bytes(), None, DATE), Ok(None));
    let metadata = read(&written, &LabelNames::default()).expect("read");
    assert_eq!(metadata.rating, Rating::new(3));
}

#[test]
fn a_rating_written_meanwhile_keeps_the_settings_ours_and_survives_their_removal() {
    let written = put(PLAIN.as_bytes(), Some(&exposure(50)));
    let rated = patch(&written, &XmpChange::Rating(Rating::MAX), &LabelNames::default(), DATE)
        .expect("patched")
        .expect("changed");

    assert_eq!(settings_state(&rated), Ok(SettingsState::Ours(exposure(50))));
    let removed = put(&rated, None);
    assert_eq!(
        read(&removed, &LabelNames::default()).expect("read").rating,
        Some(Rating::MAX)
    );
    assert_eq!(settings_state(&removed), Ok(SettingsState::Absent));
}

#[test]
fn settings_of_another_program_and_changed_own_settings_are_refused() {
    let ours = String::from_utf8(put(PLAIN.as_bytes(), Some(&exposure(50)))).expect("utf-8");
    let theirs = PLAIN.replace(
        "xmp:Rating=\"3\"",
        "xmp:Rating=\"3\" xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\" crs:Exposure2012=\"+0.50\"",
    );
    let saved = PLAIN.replace(
        "xmp:Rating=\"3\"",
        "xmp:Rating=\"3\" xmlns:s=\"http://ns.adobe.com/camera-raw-saved-settings/1.0/\" s:SavedSettings=\"x\"",
    );
    let nested = PLAIN.replace(
        "</rdf:RDF>",
        "<rdf:Description><h:a xmlns:h=\"urn:x\"><crs:Look xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"/></h:a></rdf:Description></rdf:RDF>",
    );
    for foreign in [
        theirs,
        saved,
        nested,
        ours.replace("+0.50", "+0.60"),
        ours.replace("crs:HasSettings", "crs:Sharpness=\"40\" crs:HasSettings"),
        ours.replace("prrs:SettingsDigest=\"", "prrs:SettingsDigest=\"0"),
    ] {
        assert_eq!(
            settings_state(foreign.as_bytes()),
            Ok(SettingsState::Foreign),
            "{foreign}"
        );
        for change in [Some(exposure(10)), None] {
            assert_eq!(
                patch_settings(foreign.as_bytes(), change.as_ref(), DATE),
                Err(XmpError::ForeignSettings),
                "{foreign}"
            );
        }
    }
}

#[test]
fn a_self_closed_rdf_takes_the_settings() {
    let empty = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/></x:xmpmeta>";

    let written = put(empty.as_bytes(), Some(&exposure(50)));

    assert_eq!(settings_state(&written), Ok(SettingsState::Ours(exposure(50))));
}

#[test]
fn what_cannot_be_written_is_named_and_not_written() {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point::default(),
            to: Point { x: 0, y: 50_000 },
        },
        range: None,
        tone: MaskTone {
            exposure: -50,
            ..MaskTone::default()
        },
    };
    let recipe = EditRecipe {
        exposure: 500,
        temperature: 5,
        crop: Some(CropRecipe {
            size: 900,
            ..CropRecipe::default()
        }),
        develop: DevelopTone {
            shadows: 20,
            ..DevelopTone::default()
        },
        geometry: Geometry {
            turns: 1,
            straighten: 100,
            ..Geometry::default()
        },
        raw: RawRecipe {
            source: 1,
            exposure: 100,
            ..RawRecipe::default()
        },
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    };

    let (settings, left_out) = tone_settings(&recipe);

    assert_eq!(
        settings,
        ToneSettings {
            exposure: 200,
            shadows: 20,
            ..ToneSettings::default()
        }
    );
    assert_eq!(
        left_out,
        [
            LeftOut::WhiteBalance,
            LeftOut::SensorDevelopment,
            LeftOut::Crop,
            LeftOut::Turns,
            LeftOut::Straighten,
            LeftOut::Masks,
        ]
    );
    let mut tilted = EditRecipe::default();
    tilted.geometry.perspective.vertical = 100;
    assert_eq!(tone_settings(&tilted).1, [LeftOut::Perspective]);
}

#[test]
fn a_removal_that_is_on_is_named_as_left_out() {
    let recipe = |on: bool| {
        let removal = Removal {
            on,
            strokes: Vec::new(),
            patch: BlobKey::parse(&"ab".repeat(32)).expect("key"),
            pixels: None,
            area: (Point { x: 0, y: 0 }, Point { x: 100, y: 100 }),
            opacity: 100,
            feather: 0,
            raw: RawRecipe::default(),
            made: RemovalMade::default(),
        };
        EditRecipe {
            locals: Some(Arc::new(Locals {
                removals: vec![Arc::new(removal)],
                ..Locals::default()
            })),
            ..EditRecipe::default()
        }
    };

    assert_eq!(tone_settings(&recipe(true)).1, [LeftOut::Spots]);
    assert!(tone_settings(&recipe(false)).1.is_empty());
}

#[test]
fn the_switch_is_off_by_default_and_unknown_fields_survive_it() {
    let disk = FakeFileSystem::new();
    disk.add_dir(r"C:\data");
    let path = Path::new(r"C:\data\metadata-settings.json");
    disk.add_file(path, br#"{"version":1,"future":7}"#);
    let mut file = MetadataSettingsFile::load(&disk, path);
    assert!(!file.settings.settings_xmp && !MetadataSettings::default().settings_xmp);

    file.settings.settings_xmp = true;
    file.save(&disk, path).expect("save");

    let loaded = MetadataSettingsFile::load(&disk, path);
    assert!(loaded.settings.settings_xmp);
    let saved = String::from_utf8(disk.file_content(path).expect("content")).expect("utf-8");
    assert!(saved.contains("\"future\": 7"), "{saved}");
}

#[test]
fn only_one_proprietary_raw_of_a_base_name_takes_settings() {
    let disk = FakeFileSystem::new();
    for name in [
        r"C:\p\a.cr3",
        r"C:\p\a.jpg",
        r"C:\p\b.cr3",
        r"C:\p\b.nef",
        r"C:\p\c.dng",
    ] {
        disk.add_file(name, b"x");
    }
    let target = |photo: &str| settings_target(&disk, photo).expect("listed");

    assert_eq!(
        target(r"C:\p\a.cr3").expect("a RAW").sidecar,
        PathBuf::from(r"C:\p\a.xmp")
    );
    assert_eq!(target(r"C:\p\a.jpg"), Err(SettingsRefusal::NotARaw));
    assert_eq!(target(r"C:\p\c.dng"), Err(SettingsRefusal::NotARaw));
    assert_eq!(target(r"C:\p\b.cr3"), Err(SettingsRefusal::SharedSidecar));
    assert_eq!(target(r"C:\p\b.nef"), Err(SettingsRefusal::SharedSidecar));
}

/// `ReplaceFileW` in miniature on the in-memory disk.
struct Replacer(Arc<FakeFileSystem>);

impl FileReplacer for Replacer {
    fn is_read_only(&self, _path: &Path) -> io::Result<bool> {
        Ok(false)
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        self.0.move_file(target, displaced)?;
        self.0.move_file(replacement, target)
    }
}

fn writer(disk: &Arc<FakeFileSystem>) -> SidecarWriter {
    let backups = BackupStore::new(disk.clone(), PathBuf::from(r"C:\data\xmp-backup"), 16 * 1024 * 1024);
    SidecarWriter::new(
        disk.clone(),
        Arc::new(Replacer(disk.clone())),
        Arc::new(SystemClock),
        backups,
    )
}

fn save(
    disk: &Arc<FakeFileSystem>,
    block: Option<&SettingsBlock>,
    expected: SettingsExpected<'_>,
    seed: &XmpMetadata,
) -> Result<WriteOutcome, SidecarError> {
    writer(disk)
        .write_settings(
            Path::new(IMAGE),
            Path::new(SIDECAR),
            block,
            expected,
            &LabelNames::default(),
            seed,
        )
        .map(|write| write.outcome)
}

fn disk() -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(IMAGE, b"raw");
    disk.add_dir(r"C:\data");
    disk
}

#[test]
fn a_new_sidecar_starts_from_the_seed_and_a_removal_creates_nothing() {
    let disk = disk();
    let seed = XmpMetadata {
        rating: Rating::new(4),
        ..XmpMetadata::default()
    };

    let nothing = save(&disk, None, SettingsExpected::Anything, &seed);
    assert_eq!(nothing.expect("nothing"), WriteOutcome::Unchanged);
    assert_eq!(disk.file_content(SIDECAR), None);

    let created = save(&disk, Some(&exposure(50)), SettingsExpected::Anything, &seed);

    assert_eq!(created.expect("created"), WriteOutcome::Created);
    let bytes = disk.file_content(SIDECAR).expect("sidecar");
    assert_eq!(
        read(&bytes, &LabelNames::default()).expect("read").rating,
        Rating::new(4)
    );
    assert_eq!(settings_state(&bytes), Ok(SettingsState::Ours(exposure(50))));
}

#[test]
fn a_foreign_sidecar_and_an_unexpected_one_keep_their_bytes_and_get_no_backup() {
    let disk = disk();
    let theirs = PLAIN.replace(
        "xmp:Rating=\"3\"",
        "xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\" crs:Contrast2012=\"+9\"",
    );
    disk.add_file(SIDECAR, theirs.as_bytes());
    let seed = XmpMetadata::default();

    let refused = save(&disk, Some(&exposure(50)), SettingsExpected::Anything, &seed);
    assert!(
        matches!(refused, Err(SidecarError::Xmp(XmpError::ForeignSettings))),
        "{refused:?}"
    );
    assert_eq!(disk.file_content(SIDECAR), Some(theirs.into_bytes()));
    assert!(
        disk.all_files()
            .iter()
            .all(|path| !path.to_string_lossy().contains("xmp-backup"))
    );

    let ours = put(PLAIN.as_bytes(), Some(&exposure(50)));
    disk.add_file(SIDECAR, &ours);
    let other = exposure(10).digest();
    for expected in [SettingsExpected::Digest(&other), SettingsExpected::Absent] {
        let refused = save(&disk, None, expected, &seed);
        assert!(matches!(refused, Err(SidecarError::NotExpected)), "{refused:?}");
    }
    assert_eq!(disk.file_content(SIDECAR), Some(ours));
    let digest = exposure(50).digest();
    let removed = save(&disk, None, SettingsExpected::Digest(&digest), &seed);
    assert_eq!(removed.expect("removed"), WriteOutcome::Updated);
    assert_eq!(
        settings_state(&disk.file_content(SIDECAR).expect("sidecar")),
        Ok(SettingsState::Absent)
    );
}

fn curve_lines(written: &str) -> Vec<&str> {
    written
        .split("<rdf:li>")
        .skip(1)
        .filter_map(|rest| rest.split("</rdf:li>").next())
        .collect()
}

#[test]
fn free_points_are_written_as_the_curve_and_the_older_curve_keeps_its_digest() {
    let older = block(ToneSettings {
        curve: [10, -20, 0],
        ..ToneSettings::default()
    });
    assert_eq!(older.digest(), "ecb27bcd8478a354150cc4647f709292");

    let free = block(ToneSettings {
        points: PointCurve(vec![(0, 500), (2500, 2000), (7000, 8000), (10_000, 9500)]),
        ..ToneSettings::default()
    });
    assert_eq!(free.digest(), "f286794e5a00a88522fb2484e015999f");

    let written = put(PLAIN.as_bytes(), Some(&free));

    let written = text(&written);
    assert_eq!(curve_lines(written), ["0, 13", "64, 51", "179, 204", "255, 242"]);
    assert!(written.contains("crs:ToneCurveName2012=\"Custom\""), "{written}");
    assert_eq!(settings_state(written.as_bytes()), Ok(SettingsState::Ours(free)));
}

#[test]
fn the_curve_of_all_channels_is_taken_over_and_the_channel_curves_are_left_out() {
    let all = PointCurve(vec![(0, 500), (10_000, 9500)]);
    let recipe = EditRecipe {
        develop: DevelopTone {
            curves: Some(Arc::new(Curves {
                all: all.clone(),
                green: PointCurve(vec![(0, 0), (5000, 6000)]),
                ..Curves::default()
            })),
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };

    let (settings, left_out) = tone_settings(&recipe);

    assert_eq!(
        settings,
        ToneSettings {
            points: all,
            ..ToneSettings::default()
        }
    );
    assert_eq!(left_out, [LeftOut::ChannelCurves]);
}

#[test]
fn colour_grading_is_named_as_left_out_and_a_hue_alone_is_not() {
    let graded = |saturation| EditRecipe {
        develop: DevelopTone {
            grading: Grading {
                hue: [40, 0, 0, 0],
                saturation: [saturation, 0, 0, 0],
                ..Grading::default()
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };

    assert_eq!(tone_settings(&graded(10)).1, [LeftOut::ColourGrading]);
    assert!(tone_settings(&graded(0)).1.is_empty());
}

#[test]
fn grain_is_named_as_left_out() {
    let recipe = EditRecipe {
        develop: DevelopTone {
            grain: Grain {
                amount: 20,
                ..Grain::default()
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };

    assert_eq!(tone_settings(&recipe).1, [LeftOut::Grain]);
}

/// The app's own settings, with a curve, and `change` made to their text. The values, and so the digest, stay the same.
fn ours_with(change: impl Fn(&str) -> String) -> SettingsState {
    let own = block(ToneSettings {
        exposure: 50,
        curve: [10, -20, 0],
        ..ToneSettings::default()
    });
    let written = put(PLAIN.as_bytes(), Some(&own));
    assert_eq!(settings_state(&written), Ok(SettingsState::Ours(own)));
    let changed = change(text(&written));
    assert_ne!(changed.as_bytes(), written.as_slice(), "the change found its place");
    settings_state(changed.as_bytes()).expect("still a document")
}

#[test]
fn own_values_in_another_shape_are_no_longer_ours() {
    let once = |from: &'static str, to: &'static str| move |text: &str| text.replacen(from, to, 1);
    let shapes = [
        (
            "a list with an attribute",
            ours_with(once("<rdf:Seq>", "<rdf:Seq rdf:ID=\"x\">")),
        ),
        ("a bag", ours_with(|text| text.replace("rdf:Seq>", "rdf:Bag>"))),
        ("two lists", ours_with(once("</rdf:Seq>", "</rdf:Seq><rdf:Seq/>"))),
        (
            "a point with an attribute",
            ours_with(once("<rdf:li>64", "<rdf:li xml:lang=\"en\">64")),
        ),
        (
            "a point with an element",
            ours_with(once("64, 67</rdf:li>", "64, 67<rdf:x/></rdf:li>")),
        ),
        (
            "a curve with an attribute",
            ours_with(once("<crs:ToneCurvePV2012>", "<crs:ToneCurvePV2012 rdf:ID=\"x\">")),
        ),
        (
            "the namespace of saved settings",
            ours_with(|text| {
                text.replace(
                    "http://ns.adobe.com/camera-raw-settings/1.0/",
                    "http://ns.adobe.com/camera-raw-saved-settings/1.0/",
                )
            }),
        ),
        (
            "a value on an inner element",
            ours_with(|text| {
                let value = " crs:Exposure2012=\"+0.50\"";
                let moved = text.replacen("crs:Exposure2012=\"+0.50\"", "", 1);
                let end = moved.rfind("</rdf:Description>").expect("the own description");
                format!("{}<rdf:value{value}/>{}", &moved[..end], &moved[end..])
            }),
        ),
    ];
    for (name, state) in shapes {
        assert_eq!(state, SettingsState::Foreign, "{name}");
    }
}

#[test]
fn a_digest_of_another_namespace_says_nothing() {
    let state = ours_with(|text| {
        text.replacen(
            "xmp:Rating=\"3\"",
            "xmp:Rating=\"3\" xmlns:o=\"urn:other\" o:SettingsDigest=\"x\"",
            1,
        )
    });
    assert!(matches!(state, SettingsState::Ours(_)), "{state:?}");
}

#[test]
fn colour_noise_alone_is_named_and_neutral_channel_curves_are_not() {
    let mut recipe = EditRecipe {
        exposure: 10,
        ..EditRecipe::default()
    };
    recipe.develop.detail.noise_color = 20;
    assert_eq!(tone_settings(&recipe).1, [LeftOut::NoiseReduction]);

    recipe.develop.detail.noise_color = 0;
    recipe.develop.curves = Some(Arc::new(Curves::default()));
    assert!(tone_settings(&recipe).1.is_empty());
}

/// Another program may merge the app's settings with its own values into one element.
#[test]
fn a_removal_takes_only_the_own_settings_out_of_a_shared_element() {
    let own = block(ToneSettings {
        exposure: 50,
        curve: [10, -20, 0],
        ..ToneSettings::default()
    });
    let written = put(PLAIN.as_bytes(), Some(&own));
    let written = text(&written);
    let mark = written.find("prrs:SettingsDigest").expect("the mark");
    let end = written.rfind("</rdf:Description>").expect("the own description");
    let shared = [
        (mark, "xmlns:o=\"urn:other\" o:Kept=\"1\" "),
        (end, "<o:Kept xmlns:o=\"urn:other\">1</o:Kept>"),
        (end, "<!-- Kept -->"),
        (end, "Kept"),
    ];
    for (at, other) in shared {
        let merged = format!("{}{other}{}", &written[..at], &written[at..]);
        assert!(
            matches!(settings_state(merged.as_bytes()), Ok(SettingsState::Ours(_))),
            "{other}"
        );

        let removed = put(merged.as_bytes(), None);

        let removed = text(&removed);
        assert!(removed.contains("Kept"), "{other}: {removed}");
        assert!(removed.contains("xmp:Rating=\"3\""), "{other}: {removed}");
        assert!(!removed.contains("crs:Exposure2012"), "{other}: {removed}");
        assert_eq!(settings_state(removed.as_bytes()), Ok(SettingsState::Absent), "{other}");
    }
}

#[test]
fn camera_calibration_is_written_under_its_names_and_removing_it_gives_the_old_bytes_back() {
    let recipe = EditRecipe {
        develop: DevelopTone {
            calibration: Calibration {
                red_hue: 1,
                red_saturation: -2,
                green_hue: 3,
                green_saturation: -4,
                blue_hue: 100,
                blue_saturation: -100,
                shadow_tint: 7,
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };
    let (settings, left_out) = tone_settings(&recipe);
    assert!(left_out.is_empty(), "{left_out:?}");
    let own = block(settings);
    assert_eq!(own.digest(), "250ae588e489e27c8a1ee3fcc8de7ef4");

    let written = put(PLAIN.as_bytes(), Some(&own));

    for part in [
        "crs:RedHue=\"+1\"",
        "crs:RedSaturation=\"-2\"",
        "crs:GreenHue=\"+3\"",
        "crs:GreenSaturation=\"-4\"",
        "crs:BlueHue=\"+100\"",
        "crs:BlueSaturation=\"-100\"",
        "crs:ShadowTint=\"+7\"",
    ] {
        assert!(text(&written).contains(part), "{part}: {}", text(&written));
    }
    assert!(!text(&written).contains("CameraProfile"));
    assert_eq!(settings_state(&written), Ok(SettingsState::Ours(own)));
    assert_eq!(text(&put(&written, None)), PLAIN);
}
