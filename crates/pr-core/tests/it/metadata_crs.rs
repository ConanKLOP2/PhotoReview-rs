//! Tone settings of a RAW in its sidecar (`metadata::crs`). Rust-only, no C# counterpart.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Removal, RemovalMade, Shape};
use pr_core::edit::recipe::{
    AiNoise, Calibration, ColorMix, CropRecipe, Curves, Detail, DevelopTone, EditRecipe, Geometry, Grading, Grain,
    PointCurve, Presence, RawRecipe, Vignette,
};
use pr_core::metadata::{
    BackupStore, Frame, LabelNames, LeftOut, Rating, RawFrame, SettingsBlock, SettingsExpected, SettingsRefusal,
    SettingsState, SidecarError, SidecarWriter, ToneSettings, WriteOutcome, XmpChange, XmpError, XmpMetadata,
    needs_frame, patch, patch_settings, placed_settings, read, settings_state, settings_target, tone_settings,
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
            recovery: 10,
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
            exposure: 300,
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
fn the_curve_of_all_channels_and_the_channel_curves_are_taken_over() {
    let all = PointCurve(vec![(0, 500), (10_000, 9500)]);
    let green = PointCurve(vec![(0, 0), (5000, 6000)]);
    let recipe = EditRecipe {
        develop: DevelopTone {
            curves: Some(Arc::new(Curves {
                all: all.clone(),
                green: green.clone(),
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
            channels: [PointCurve::default(), green, PointCurve::default()],
            ..ToneSettings::default()
        }
    );
    assert!(left_out.is_empty(), "{left_out:?}");
}

#[test]
fn colour_grading_is_written_only_when_it_changes_pixels() {
    let graded = |saturation| EditRecipe {
        develop: DevelopTone {
            grading: Grading {
                hue: [40, 0, 0, 359],
                saturation: [saturation, 0, 0, 0],
                luminance: [0; 4],
                ..Grading::default()
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };

    let (settings, left_out) = tone_settings(&graded(10));
    assert!(left_out.is_empty(), "{left_out:?}");
    let written = put(PLAIN.as_bytes(), Some(&block(settings)));
    for part in [
        "crs:SplitToningShadowHue=\"40\"",
        "crs:SplitToningShadowSaturation=\"10\"",
        "crs:ColorGradeGlobalHue=\"359\"",
        "crs:ColorGradeBlending=\"50\"",
    ] {
        assert!(text(&written).contains(part), "{part}: {}", text(&written));
    }
    assert!(!text(&written).contains("SplitToningBalance"));
    let (settings, left_out) = tone_settings(&graded(0));
    assert!(left_out.is_empty());
    assert_eq!(SettingsBlock::of(&settings), None);
}

/// The settings of `develop` as written over [`PLAIN`], checked to be the app's own and removable.
fn written_of(develop: DevelopTone) -> String {
    let recipe = EditRecipe {
        develop,
        ..EditRecipe::default()
    };
    let (settings, left_out) = tone_settings(&recipe);
    assert!(left_out.is_empty(), "{left_out:?}");
    let own = block(settings);
    let written = put(PLAIN.as_bytes(), Some(&own));
    assert_eq!(settings_state(&written), Ok(SettingsState::Ours(own)));
    assert_eq!(text(&put(&written, None)), PLAIN);
    text(&written).to_owned()
}

fn assert_parts(written: &str, parts: &[&str]) {
    for part in parts {
        assert!(written.contains(part), "{part}: {written}");
    }
}

#[test]
fn every_grading_range_is_written_under_its_names() {
    let written = written_of(DevelopTone {
        grading: Grading {
            hue: [1, 2, 3, 4],
            saturation: [5, 6, 7, 100],
            luminance: [-100, -9, 10, 100],
            blending: -50,
            balance: -100,
        },
        ..DevelopTone::default()
    });

    assert_parts(
        &written,
        &[
            "crs:SplitToningShadowHue=\"1\"",
            "crs:ColorGradeMidtoneHue=\"2\"",
            "crs:SplitToningHighlightHue=\"3\"",
            "crs:ColorGradeGlobalHue=\"4\"",
            "crs:SplitToningShadowSaturation=\"5\"",
            "crs:ColorGradeMidtoneSat=\"6\"",
            "crs:SplitToningHighlightSaturation=\"7\"",
            "crs:ColorGradeGlobalSat=\"100\"",
            "crs:ColorGradeShadowLum=\"-100\"",
            "crs:ColorGradeMidtoneLum=\"-9\"",
            "crs:ColorGradeHighlightLum=\"+10\"",
            "crs:ColorGradeGlobalLum=\"+100\"",
            "crs:ColorGradeBlending=\"0\"",
            "crs:SplitToningBalance=\"-100\"",
        ],
    );
    let wide = written_of(DevelopTone {
        grading: Grading {
            luminance: [1, 0, 0, 0],
            blending: 50,
            ..Grading::default()
        },
        ..DevelopTone::default()
    });
    assert_parts(&wide, &["crs:ColorGradeBlending=\"100\""]);
}

#[test]
fn the_colour_mix_is_written_per_band() {
    let written = written_of(DevelopTone {
        mix: ColorMix {
            hue: [1, 2, 3, 4, 5, 6, 7, 8],
            saturation: [-100, 0, 0, 0, 0, 0, 0, 100],
            luminance: [0, -2, 0, 0, 0, 0, 0, 0],
        },
        ..DevelopTone::default()
    });

    assert_parts(
        &written,
        &[
            "crs:HueAdjustmentRed=\"+1\"",
            "crs:HueAdjustmentOrange=\"+2\"",
            "crs:HueAdjustmentYellow=\"+3\"",
            "crs:HueAdjustmentGreen=\"+4\"",
            "crs:HueAdjustmentAqua=\"+5\"",
            "crs:HueAdjustmentBlue=\"+6\"",
            "crs:HueAdjustmentPurple=\"+7\"",
            "crs:HueAdjustmentMagenta=\"+8\"",
            "crs:SaturationAdjustmentRed=\"-100\"",
            "crs:SaturationAdjustmentMagenta=\"+100\"",
            "crs:LuminanceAdjustmentOrange=\"-2\"",
        ],
    );
    assert!(!written.contains("SaturationAdjustmentOrange"), "{written}");
}

#[test]
fn presence_and_detail_are_written_and_the_threshold_is_named() {
    let written = written_of(DevelopTone {
        presence: Presence {
            clarity: 100,
            dehaze: -100,
            texture: 5,
        },
        detail: Detail {
            sharpen: 150,
            radius: -5,
            noise_luminance: 100,
            noise_color: 20,
            threshold: 0,
        },
        ..DevelopTone::default()
    });
    assert_parts(
        &written,
        &[
            "crs:Clarity2012=\"+100\"",
            "crs:Dehaze=\"-100\"",
            "crs:Texture=\"+5\"",
            "crs:Sharpness=\"150\"",
            "crs:SharpenRadius=\"+0.5\"",
            "crs:LuminanceSmoothing=\"100\"",
            "crs:ColorNoiseReduction=\"20\"",
        ],
    );

    let mut recipe = EditRecipe::default();
    recipe.develop.detail.radius = 20;
    recipe.develop.detail.threshold = 30;
    let (settings, left_out) = tone_settings(&recipe);
    assert!(left_out.is_empty(), "{left_out:?}");
    assert_eq!(SettingsBlock::of(&settings), None, "nothing shapes without sharpening");
    recipe.develop.detail.sharpen = 1;
    let (settings, left_out) = tone_settings(&recipe);
    assert_eq!(left_out, [LeftOut::SharpenThreshold]);
    let written = put(PLAIN.as_bytes(), Some(&block(settings)));
    assert_parts(text(&written), &["crs:SharpenRadius=\"+3.0\""]);
    assert!(!text(&written).contains("Threshold"));
}

#[test]
fn the_vignette_and_the_grain_are_written_on_their_scales() {
    let vignette = |amount, midpoint, feather| {
        written_of(DevelopTone {
            vignette: Vignette {
                amount,
                midpoint,
                feather,
            },
            ..DevelopTone::default()
        })
    };
    assert_parts(
        &vignette(-100, -100, 100),
        &[
            "crs:PostCropVignetteAmount=\"-100\"",
            "crs:PostCropVignetteMidpoint=\"0\"",
            "crs:PostCropVignetteFeather=\"100\"",
        ],
    );
    assert_parts(
        &vignette(100, 100, 0),
        &[
            "crs:PostCropVignetteAmount=\"+100\"",
            "crs:PostCropVignetteMidpoint=\"100\"",
            "crs:PostCropVignetteFeather=\"50\"",
        ],
    );

    let grain = |size, roughness| {
        written_of(DevelopTone {
            grain: Grain {
                amount: 20,
                size,
                roughness,
                seed: 7,
            },
            ..DevelopTone::default()
        })
    };
    assert_parts(
        &grain(0, 0),
        &[
            "crs:GrainAmount=\"20\"",
            "crs:GrainSize=\"25\"",
            "crs:GrainFrequency=\"50\"",
        ],
    );
    assert_parts(&grain(-25, 50), &["crs:GrainSize=\"0\"", "crs:GrainFrequency=\"100\""]);
    assert!(!grain(75, -50).contains("Seed"));
    assert_parts(&grain(75, -50), &["crs:GrainSize=\"100\"", "crs:GrainFrequency=\"0\""]);

    let mut recipe = EditRecipe::default();
    recipe.develop.vignette.midpoint = 10;
    assert_eq!(SettingsBlock::of(&tone_settings(&recipe).0), None);
}

#[test]
fn the_camera_match_is_not_added_to_the_exposure() {
    let mut recipe = EditRecipe {
        exposure: 50,
        raw: RawRecipe {
            exposure: 25,
            base_exposure: Some(166),
            ..RawRecipe::switched_on()
        },
        ..EditRecipe::default()
    };
    let with = placed_settings(&recipe, None).0.exposure;
    recipe.raw.base_exposure = None;

    assert_eq!(with, 75);
    assert_eq!(placed_settings(&recipe, None).0.exposure, 75);
}

#[test]
fn the_exposure_of_a_sensor_development_is_added() {
    let mut recipe = EditRecipe {
        exposure: -50,
        raw: RawRecipe {
            source: 1,
            exposure: 200,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    };

    let (settings, left_out) = tone_settings(&recipe);

    assert!(left_out.is_empty(), "{left_out:?}");
    let written = put(PLAIN.as_bytes(), Some(&block(settings)));
    assert_parts(text(&written), &["crs:Exposure2012=\"+1.50\""]);

    let others: [fn(&mut RawRecipe); 5] = [
        |raw| raw.temperature = 1,
        |raw| raw.tint = 1,
        |raw| raw.recovery = 1,
        |raw| raw.profile = 1,
        |raw| raw.camera_profile = BlobKey::parse(&"cd".repeat(32)),
    ];
    for change in others {
        let mut changed = recipe.clone();
        change(&mut changed.raw);
        assert_eq!(tone_settings(&changed).1, [LeftOut::SensorDevelopment]);
    }
    // Without a sensor development its values mean nothing.
    recipe.raw.source = 0;
    assert_eq!(tone_settings(&recipe).0.exposure, -50);
}

#[test]
fn ai_noise_reduction_is_named_while_it_shows() {
    let recipe = |strength| EditRecipe {
        ai_noise: Some(Arc::new(AiNoise {
            base: BlobKey::parse(&"ab".repeat(32)).expect("key"),
            model: "m".to_owned(),
            version: "1".to_owned(),
            strength,
        })),
        ..EditRecipe::default()
    };

    assert_eq!(tone_settings(&recipe(1)).1, [LeftOut::AiNoise]);
    assert!(tone_settings(&recipe(0)).1.is_empty());
}

#[test]
fn a_channel_curve_is_written_under_its_name_and_marked_with_it() {
    let points = PointCurve(vec![(0, 0), (5000, 6000), (10_000, 10_000)]);
    let of = |curves: Curves| {
        written_of(DevelopTone {
            curves: Some(Arc::new(curves)),
            ..DevelopTone::default()
        })
    };
    let red = of(Curves {
        red: points.clone(),
        ..Curves::default()
    });
    let green = of(Curves {
        green: points.clone(),
        ..Curves::default()
    });

    assert_parts(&red, &["<crs:ToneCurvePV2012Red>", "crs:ToneCurveName2012=\"Custom\""]);
    assert!(!red.contains("<crs:ToneCurvePV2012>"), "{red}");
    assert_eq!(curve_lines(&red), ["0, 0", "128, 153", "255, 255"]);
    assert_parts(&green, &["<crs:ToneCurvePV2012Green>"]);
    let digest = |written: &str| match settings_state(written.as_bytes()) {
        Ok(SettingsState::Ours(block)) => block.digest(),
        state => panic!("{state:?}"),
    };
    assert_ne!(digest(&red), digest(&green));
    // The mark tells the channels apart, so a renamed element is no longer the app's own.
    let renamed = red.replace("ToneCurvePV2012Red", "ToneCurvePV2012Blue");
    assert_eq!(settings_state(renamed.as_bytes()), Ok(SettingsState::Foreign));

    let all = of(Curves {
        all: points.clone(),
        red: points.clone(),
        green: points.clone(),
        blue: points,
    });
    assert_eq!(curve_lines(&all).len(), 12);
}

/// The bytes an earlier version wrote for a curve, which has to stay the app's own.
#[test]
fn a_block_of_an_earlier_version_is_still_ours_and_removed_byte_for_byte() {
    let old = [
        "",
        "  <rdf:Description rdf:about=\"\"",
        "    xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"",
        "    xmlns:prrs=\"urn:photoreview-rs:develop:1.0\"",
        "    prrs:SettingsDigest=\"ecb27bcd8478a354150cc4647f709292\"",
        "    crs:HasSettings=\"True\"",
        "    crs:ProcessVersion=\"11.0\"",
        "    crs:ToneCurveName2012=\"Custom\">",
        "   <crs:ToneCurvePV2012>",
        "    <rdf:Seq>",
        "     <rdf:li>0, 0</rdf:li>",
        "     <rdf:li>64, 67</rdf:li>",
        "     <rdf:li>128, 121</rdf:li>",
        "     <rdf:li>191, 191</rdf:li>",
        "     <rdf:li>255, 255</rdf:li>",
        "    </rdf:Seq>",
        "   </crs:ToneCurvePV2012>",
        "  </rdf:Description>",
    ]
    .join("\r\n");
    let written = PLAIN.replace("\r\n </rdf:RDF>", &format!("{old}\r\n </rdf:RDF>"));
    let own = block(ToneSettings {
        curve: [10, -20, 0],
        ..ToneSettings::default()
    });

    assert_eq!(settings_state(written.as_bytes()), Ok(SettingsState::Ours(own.clone())));
    assert_eq!(patch_settings(written.as_bytes(), Some(&own), DATE), Ok(None));
    assert_eq!(text(&put(PLAIN.as_bytes(), Some(&own))), written);
    assert_eq!(text(&put(written.as_bytes(), None)), PLAIN);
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
fn neutral_channel_curves_are_not_written() {
    let mut recipe = EditRecipe::default();
    recipe.develop.curves = Some(Arc::new(Curves::default()));

    let (settings, left_out) = tone_settings(&recipe);

    assert!(left_out.is_empty());
    assert_eq!(SettingsBlock::of(&settings), None);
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

/// A file of `orientation` whose upright picture the edit was made on.
fn frame(orientation: i32, picture: (i32, i32), straightened: (i32, i32)) -> Frame {
    Frame {
        raw: RawFrame {
            orientation,
            width: picture.0,
            height: picture.1,
        },
        picture,
        straightened,
    }
}

fn straightened(hundredths: i32) -> EditRecipe {
    EditRecipe {
        geometry: Geometry {
            straighten: hundredths,
            ..Geometry::default()
        },
        ..EditRecipe::default()
    }
}

/// The settings of `recipe` in `frame` over [`PLAIN`], checked to be the app's own and removable byte for byte.
fn placed(recipe: &EditRecipe, frame: &Frame) -> (String, Vec<LeftOut>) {
    let (settings, left_out) = placed_settings(recipe, Some(frame));
    let own = block(settings);
    let written = put(PLAIN.as_bytes(), Some(&own));
    assert_eq!(settings_state(&written), Ok(SettingsState::Ours(own)));
    assert_eq!(text(&put(&written, None)), PLAIN);
    (text(&written).to_owned(), left_out)
}

/// A straightened Leica M11-P picture: Lightroom wrote 0.025221, 0, 0.974779, 1 and 1.38 for the same frame.
#[test]
fn a_straightened_picture_is_written_as_the_corners_of_the_tilted_frame() {
    let (written, left_out) = placed(&straightened(-138), &frame(1, (9528, 6328), (9197, 6108)));

    assert!(left_out.is_empty(), "{left_out:?}");
    assert_parts(
        &written,
        &[
            "crs:HasCrop=\"True\"",
            "crs:CropLeft=\"0.025229\"",
            "crs:CropTop=\"0.000022\"",
            "crs:CropRight=\"0.974771\"",
            "crs:CropBottom=\"0.999978\"",
            "crs:CropAngle=\"1.38\"",
            "crs:CropConstrainToWarp=\"0\"",
        ],
    );
}

#[test]
fn a_crop_is_written_in_the_stored_picture_of_each_orientation() {
    // The upper left quarter of the upright picture.
    let recipe = EditRecipe {
        crop: Some(CropRecipe {
            size: 500,
            offset_x: -1000,
            offset_y: -1000,
            ..CropRecipe::default()
        }),
        geometry: Geometry {
            turns: 1,
            ..Geometry::default()
        },
        ..EditRecipe::default()
    };
    for (orientation, picture, [left, top, right, bottom]) in [
        (1, (1000, 500), ["0.000000", "0.000000", "0.500000", "0.500000"]),
        (3, (1000, 500), ["0.500000", "0.500000", "1.000000", "1.000000"]),
        (6, (500, 1000), ["0.000000", "0.500000", "0.500000", "1.000000"]),
        (8, (500, 1000), ["0.500000", "0.000000", "1.000000", "0.500000"]),
    ] {
        let (written, left_out) = placed(&recipe, &frame(orientation, picture, picture));

        assert_eq!(left_out, [LeftOut::Turns], "{orientation}");
        assert_parts(
            &written,
            &[
                &format!("crs:CropLeft=\"{left}\""),
                &format!("crs:CropTop=\"{top}\""),
                &format!("crs:CropRight=\"{right}\""),
                &format!("crs:CropBottom=\"{bottom}\""),
                "crs:CropAngle=\"0\"",
            ],
        );
    }
}

#[test]
fn a_crop_that_cannot_be_placed_is_named() {
    let mut recipe = straightened(100);
    recipe.crop = Some(CropRecipe {
        size: 500,
        ..CropRecipe::default()
    });
    assert!(needs_frame(&recipe));
    let good = frame(1, (6000, 4000), (5900, 3930));
    let mirrored = frame(2, (6000, 4000), (5900, 3930));
    // The file says it is on its side, but its picture is wider than high.
    let odd = frame(6, (6000, 4000), (5900, 3930));
    let mut wide = good;
    wide.raw.height = 3376;
    for bad in [None, Some(&mirrored), Some(&odd), Some(&wide)] {
        let (settings, left_out) = placed_settings(&recipe, bad);
        assert_eq!(left_out, [LeftOut::Crop, LeftOut::Straighten], "{bad:?}");
        assert_eq!(SettingsBlock::of(&settings), None);
    }
    recipe.lens.distortion = 1;
    let (_, left_out) = placed_settings(&recipe, Some(&good));
    assert_eq!(left_out, [LeftOut::Crop, LeftOut::Straighten, LeftOut::Lens]);
}

fn local_mask(invert: bool, shape: Shape) -> Arc<Mask> {
    Arc::new(Mask {
        on: true,
        invert,
        shape,
        range: None,
        tone: MaskTone {
            exposure: -50,
            contrast: 20,
            ..MaskTone::default()
        },
    })
}

fn with_masks(masks: Vec<Arc<Mask>>) -> EditRecipe {
    EditRecipe {
        locals: Some(Arc::new(Locals {
            masks,
            ..Locals::default()
        })),
        ..EditRecipe::default()
    }
}

fn radial(angle: i32) -> Shape {
    Shape::Radial {
        center: Point { x: 25_000, y: 50_000 },
        rx: 10_000,
        ry: 5_000,
        angle,
        feather: 40,
    }
}

fn linear() -> Shape {
    Shape::Linear {
        from: Point::default(),
        to: Point { x: 0, y: 50_000 },
    }
}

#[test]
fn linear_and_upright_radial_masks_are_written_in_the_stored_picture() {
    let portrait = frame(6, (4000, 6000), (4000, 6000));

    let (written, left_out) = placed(
        &with_masks(vec![local_mask(false, linear()), local_mask(false, radial(0))]),
        &portrait,
    );

    assert!(left_out.is_empty(), "{left_out:?}");
    assert_parts(
        &written,
        &[
            "<crs:GradientBasedCorrections>",
            "crs:What=\"Mask/Gradient\"",
            "crs:FullX=\"0.000000\"",
            "crs:FullY=\"1.000000\"",
            "crs:ZeroX=\"0.500000\"",
            "crs:ZeroY=\"1.000000\"",
            "<crs:CircularGradientBasedCorrections>",
            "crs:What=\"Mask/CircularGradient\"",
            "crs:Left=\"0.450000\"",
            "crs:Right=\"0.550000\"",
            "crs:Top=\"0.600000\"",
            "crs:Bottom=\"0.900000\"",
            "crs:Feather=\"40\"",
            "crs:Flipped=\"true\"",
            "crs:LocalExposure2012=\"-0.125000\"",
            "crs:LocalContrast2012=\"0.200000\"",
        ],
    );
    assert!(!written.contains("LocalShadows2012"), "{written}");

    let (turned, _) = placed(
        &with_masks(vec![local_mask(true, linear()), local_mask(true, radial(-9_000))]),
        &portrait,
    );
    assert_parts(
        &turned,
        &[
            "crs:FullX=\"0.500000\"",
            "crs:ZeroX=\"0.000000\"",
            "crs:Left=\"0.400000\"",
            "crs:Right=\"0.600000\"",
            "crs:Top=\"0.675000\"",
            "crs:Bottom=\"0.825000\"",
            "crs:Flipped=\"false\"",
        ],
    );
}

#[test]
fn other_masks_are_named_and_changed_masks_are_no_longer_ours() {
    let landscape = frame(1, (6000, 4000), (6000, 4000));
    let recipe = with_masks(vec![local_mask(false, radial(4_500)), local_mask(false, Shape::All)]);
    let (settings, left_out) = placed_settings(&recipe, Some(&landscape));
    assert_eq!(left_out, [LeftOut::Masks]);
    assert_eq!(SettingsBlock::of(&settings), None);

    let recipe = with_masks(vec![local_mask(false, linear()), local_mask(false, Shape::All)]);
    let (written, left_out) = placed(&recipe, &landscape);
    assert_eq!(left_out, [LeftOut::SomeMasks]);
    for changed in [
        written.replacen("crs:FullY=\"0.000000\"", "crs:FullY=\"0.100000\"", 1),
        written.replacen("crs:What=\"Correction\"", "crs:What=\"Correction\" crs:Extra=\"1\"", 1),
        written.replacen("</rdf:Seq>", "<rdf:li/></rdf:Seq>", 1),
        written.replace("GradientBasedCorrections", "CircularGradientBasedCorrections"),
    ] {
        assert_ne!(changed, written);
        assert_eq!(
            settings_state(changed.as_bytes()),
            Ok(SettingsState::Foreign),
            "{changed}"
        );
    }
}

#[test]
fn masks_are_not_placed_in_a_document_that_says_the_photo_was_turned() {
    let landscape = frame(1, (6000, 4000), (6000, 4000));
    let (settings, _) = placed_settings(&with_masks(vec![local_mask(false, linear())]), Some(&landscape));
    let own = block(settings);
    let turned = |value: &str| {
        PLAIN.replace(
            "xmp:Rating=\"3\"",
            &format!("xmp:Rating=\"3\" xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" tiff:Orientation=\"{value}\""),
        )
    };

    assert_eq!(
        patch_settings(turned("6").as_bytes(), Some(&own), DATE),
        Err(XmpError::TurnedElsewhere)
    );
    assert!(put(turned("1").as_bytes(), Some(&own)).len() > PLAIN.len());
    // Without a mask the orientation says nothing about the settings.
    assert!(put(turned("6").as_bytes(), Some(&exposure(50))).len() > PLAIN.len());
}

#[test]
fn the_settings_state_of_a_deeply_nested_sidecar_is_found_in_linear_time() {
    const DEPTH: usize = 30_000;
    let nested = format!("{}{}", "<a>".repeat(DEPTH), "</a>".repeat(DEPTH));
    let document = PLAIN.replace(
        "\"2026-12-26T10:00:00Z\"/>",
        &format!("\"2026-12-26T10:00:00Z\">{nested}</rdf:Description>"),
    );
    let started = std::time::Instant::now();

    assert_eq!(settings_state(document.as_bytes()), Ok(SettingsState::Absent));

    // A walk of all ancestors of every element is over a thousand million steps here.
    let taken = started.elapsed();
    assert!(taken < std::time::Duration::from_secs(5), "{taken:?}");
}
