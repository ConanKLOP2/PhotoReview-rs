//! `edits.json` and `presets.json` shared with the last build before `DevelopSet`, on real files under a `TempRoot`.
//! Rust-only, no C# counterpart.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape};
use pr_core::edit::local_store::{LocalStore, LocalsKey};
use pr_core::edit::preset::{PresetStore, PresetValues};
use pr_core::edit::recipe::{
    Calibration, ColorMix, CropRecipe, Curves, Detail, DevelopSet, DevelopTone, EditRecipe, Geometry, Grading, Grain,
    LensRecipe, PointCurve, Presence, RawRecipe, Vignette,
};
use pr_core::edit::store::{EditStore, Fingerprint, LocalsChange, identify};
use pr_core::io::physical::PhysicalFileSystem;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

// A whole copy of the previous code: not every item of it is called here.
#[allow(dead_code)]
#[path = "../edit_reader_a551/mod.rs"]
mod previous;

use previous::preset::{PresetStore as PreviousPresets, PresetValues as PreviousValues};
use previous::recipe as old;
use previous::store::{EditStore as PreviousStore, Fingerprint as PreviousPrint};

const PHOTO: &str = r"C:\p\a.jpg";
const OTHER: &str = r"C:\p\b.jpg";

fn print(bytes: &[u8]) -> Fingerprint {
    identify(&mut Cursor::new(bytes)).expect("identity").fingerprint
}

fn previous_print(bytes: &[u8]) -> PreviousPrint {
    previous::store::identify(&mut Cursor::new(bytes))
        .expect("identity")
        .fingerprint
}

fn store(file: &Path) -> EditStore {
    EditStore::new(Arc::new(PhysicalFileSystem), file.to_path_buf())
}

fn previous_store(file: &Path) -> PreviousStore {
    PreviousStore::new(Arc::new(PhysicalFileSystem), file.to_path_buf())
}

fn presets(file: &Path) -> PresetStore {
    PresetStore::new(Arc::new(PhysicalFileSystem), file.to_path_buf())
}

fn previous_presets(file: &Path) -> PreviousPresets {
    PreviousPresets::new(Arc::new(PhysicalFileSystem), file.to_path_buf())
}

fn text(file: &Path) -> String {
    fs::read_to_string(file).expect("file")
}

fn json_of(file: &Path) -> Value {
    serde_json::from_str(&text(file)).expect("json")
}

fn files(root: &TempRoot) -> (PathBuf, PathBuf) {
    (
        root.path().join("previous").join("file.json"),
        root.path().join("now").join("file.json"),
    )
}

fn previous_recipe(recipe: &EditRecipe) -> old::EditRecipe {
    let tone = &recipe.develop;
    old::EditRecipe {
        exposure: recipe.exposure,
        temperature: recipe.temperature,
        tint: recipe.tint,
        contrast: recipe.contrast,
        crop: recipe.crop.map(|crop| old::CropRecipe {
            ratio_width: crop.ratio_width,
            ratio_height: crop.ratio_height,
            size: crop.size,
            offset_x: crop.offset_x,
            offset_y: crop.offset_y,
        }),
        develop: old::DevelopTone {
            highlights: tone.highlights,
            shadows: tone.shadows,
            whites: tone.whites,
            blacks: tone.blacks,
            vibrance: tone.vibrance,
            saturation: tone.saturation,
            curve: tone.curve,
            mix: old::ColorMix {
                hue: tone.mix.hue,
                saturation: tone.mix.saturation,
                luminance: tone.mix.luminance,
            },
            detail: old::Detail {
                sharpen: tone.detail.sharpen,
                radius: tone.detail.radius,
                threshold: tone.detail.threshold,
                noise_luminance: tone.detail.noise_luminance,
                noise_color: tone.detail.noise_color,
            },
            vignette: old::Vignette {
                amount: tone.vignette.amount,
                midpoint: tone.vignette.midpoint,
                feather: tone.vignette.feather,
            },
        },
        geometry: old::Geometry {
            turns: recipe.geometry.turns,
            straighten: recipe.geometry.straighten,
        },
    }
}

fn everything() -> EditRecipe {
    EditRecipe {
        exposure: 40,
        temperature: -5,
        tint: 6,
        contrast: 7,
        crop: Some(CropRecipe {
            size: 500,
            offset_x: -100,
            ..CropRecipe::default()
        }),
        develop: DevelopTone {
            highlights: -40,
            curve: [1, -2, 3],
            mix: ColorMix {
                hue: [1, 2, 3, 4, 5, 6, 7, 8],
                ..ColorMix::default()
            },
            detail: Detail {
                sharpen: 25,
                radius: -3,
                ..Detail::default()
            },
            vignette: Vignette {
                amount: -29,
                ..Vignette::default()
            },
            ..DevelopTone::default()
        },
        geometry: Geometry {
            turns: 3,
            straighten: -120,
            ..Geometry::default()
        },
        lens: LensRecipe::default(),
        raw: RawRecipe::default(),
        ai_noise: None,
        locals: None,
    }
}

/// One value of the `develop` object each, and nothing else.
fn single_values() -> [EditRecipe; 5] {
    let only = |develop| EditRecipe {
        develop,
        ..EditRecipe::default()
    };
    [
        only(DevelopTone {
            shadows: 1,
            ..DevelopTone::default()
        }),
        only(DevelopTone {
            mix: everything().develop.mix,
            ..DevelopTone::default()
        }),
        only(DevelopTone {
            vignette: everything().develop.vignette,
            ..DevelopTone::default()
        }),
        EditRecipe {
            geometry: Geometry {
                turns: 1,
                straighten: 0,
                ..Geometry::default()
            },
            ..EditRecipe::default()
        },
        EditRecipe {
            geometry: Geometry {
                turns: 0,
                straighten: 1,
                ..Geometry::default()
            },
            ..EditRecipe::default()
        },
    ]
}

#[test]
fn a_develop_set_is_neutral_only_when_nothing_in_it_changes_the_picture() {
    assert!(DevelopSet::default().is_neutral());
    let whole_turn = DevelopSet {
        geometry: Geometry {
            turns: 4,
            straighten: 0,
            ..Geometry::default()
        },
        ..DevelopSet::default()
    };
    assert!(whole_turn.is_neutral());
    for recipe in single_values() {
        assert!(!recipe.develop_set().is_neutral(), "{recipe:?}");
    }
}

#[test]
fn a_recipe_holding_only_one_develop_value_survives_save_and_load() {
    for recipe in single_values() {
        let root = TempRoot::new("edit-previous");
        let file = root.path().join("edits.json");

        store(&file).save(PHOTO, print(b"a"), &recipe).expect("save");

        let book = store(&file).load().expect("load");
        assert_eq!(book.entry(PHOTO).map(|entry| entry.recipe.clone()), Some(recipe));
    }
}

#[test]
fn the_recipes_of_today_are_written_byte_for_byte_as_before() {
    let root = TempRoot::new("edit-previous");
    let (before, now) = files(&root);
    let mut steps = vec![
        (PHOTO, b"a".as_slice(), everything()),
        (
            OTHER,
            b"bb".as_slice(),
            EditRecipe {
                exposure: 10,
                ..EditRecipe::default()
            },
        ),
    ];
    steps.extend(single_values().map(|recipe| (OTHER, b"bb".as_slice(), recipe)));
    steps.push((PHOTO, b"a".as_slice(), EditRecipe::default()));

    for (path, bytes, recipe) in steps {
        previous_store(&before)
            .save(path, previous_print(bytes), &previous_recipe(&recipe))
            .expect("previous save");
        store(&now).save(path, print(bytes), &recipe).expect("save");

        assert_eq!(text(&now), text(&before), "{recipe:?}");
    }
}

#[test]
fn unknown_keys_survive_save_adopt_and_reset_and_the_previous_build_reads_the_result() {
    let root = TempRoot::new("edit-previous");
    let file = root.path().join("edits.json");
    store(&file).save(PHOTO, print(b"a"), &everything()).expect("save");
    let mut value = json_of(&file);
    value["extra"] = json!(1);
    value["edits"][0]["note"] = json!(2);
    value["edits"][0]["develop"]["future_value"] = json!(3);
    fs::write(&file, value.to_string()).expect("write");

    let changed = EditRecipe {
        exposure: 1,
        ..everything()
    };
    store(&file).save(PHOTO, print(b"a"), &changed).expect("change");
    // No file is at either path: this is the photo after a rename.
    store(&file).adopt(OTHER, print(b"a"), PHOTO).expect("adopt");

    let book = previous_store(&file).load().expect("previous load");
    let read = book.entry(OTHER).expect("copy");
    assert_eq!(read.recipe, previous_recipe(&changed));
    assert!(read.readable);

    store(&file)
        .save(OTHER, print(b"a"), &EditRecipe::default())
        .expect("reset");

    let value = json_of(&file);
    assert_eq!(value["extra"], 1);
    let entries = value["edits"].as_array().expect("edits");
    assert_eq!(entries.len(), 2);
    for entry in entries {
        assert_eq!(entry["note"], 2, "{entry}");
        assert_eq!(entry["develop"]["future_value"], 3, "{entry}");
    }
}

#[test]
fn the_previous_build_keeps_local_contrast_through_save_reset_and_adopt() {
    let root = TempRoot::new("edit-previous");
    let file = root.path().join("edits.json");
    let ours = EditRecipe {
        exposure: 3,
        develop: DevelopTone {
            presence: Presence {
                clarity: 40,
                dehaze: -25,
                texture: 60,
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };
    store(&file).save(PHOTO, print(b"a"), &ours).expect("save");

    let older = previous_store(&file);
    let theirs = old::EditRecipe {
        exposure: 9,
        ..old::EditRecipe::default()
    };
    older.save(PHOTO, previous_print(b"a"), &theirs).expect("previous save");
    // No file is at either path: this is the photo after a rename.
    older.adopt(OTHER, previous_print(b"a"), PHOTO).expect("previous adopt");
    older
        .save(OTHER, previous_print(b"a"), &old::EditRecipe::default())
        .expect("previous reset");

    let value = json_of(&file);
    let entries = value["edits"].as_array().expect("edits");
    assert_eq!(entries.len(), 2);
    for entry in entries {
        assert_eq!(entry["develop"]["clarity"], 40, "{entry}");
        assert_eq!(entry["develop"]["dehaze"], -25, "{entry}");
        assert_eq!(entry["develop"]["texture"], 60, "{entry}");
    }
    let book = store(&file).load().expect("load");
    let reset = book.entry(OTHER).map(|entry| entry.recipe.clone());
    assert_eq!(reset, Some(EditRecipe { exposure: 0, ..ours }));
}

#[test]
fn the_presets_of_today_are_written_byte_for_byte_as_before() {
    let root = TempRoot::new("edit-previous");
    let (before, now) = files(&root);
    let mut recipes = vec![everything()];
    recipes.extend(single_values());
    recipes.push(EditRecipe::default());

    for (index, recipe) in recipes.iter().enumerate() {
        // Every second one replaces the first preset, so that replacing is compared too.
        let name = if index % 2 == 0 {
            "Warm".to_owned()
        } else {
            format!("Look {index}")
        };
        let stored = previous_presets(&before).load().expect("previous load");
        let replacing = stored.iter().find(|preset| preset.name == name);
        previous_presets(&before)
            .save(&name, PreviousValues::of(&previous_recipe(recipe)), replacing)
            .expect("previous save");
        let stored = presets(&now).load().expect("load");
        let replacing = stored.iter().find(|preset| preset.name == name);
        presets(&now)
            .save(&name, PresetValues::of(recipe), replacing)
            .expect("save");

        assert_eq!(text(&now), text(&before), "{recipe:?}");
    }
}

#[test]
fn a_preset_replaced_by_the_previous_build_keeps_unknown_keys_and_loses_the_newer_marker() {
    let root = TempRoot::new("edit-previous");
    let file = root.path().join("presets.json");
    // As a later build would write it: a value this one does not know, under the next marker.
    let stored = json!({"version": 1, "presets": [{"name": "Warm", "exposure": 5, "temperature": 0, "tint": 0,
        "contrast": 0, "develop": {"sharpen": 40, "future_value": 9,
            "stamp": {"exposure": 5, "temperature": 0, "tint": 0, "contrast": 0, "fields": 3}}}]});
    fs::write(&file, stored.to_string()).expect("write");

    let older = previous_presets(&file);
    let loaded = older.load().expect("previous load");
    let replacement = PreviousValues {
        exposure: 8,
        ..PreviousValues::default()
    };
    older.save("Warm", replacement, loaded.first()).expect("replace");

    let develop = json_of(&file)["presets"][0]["develop"].clone();
    assert_eq!(develop["future_value"], 9);
    // Without the marker a later build drops what it left over.
    assert_eq!(
        develop["stamp"],
        json!({"exposure": 8, "temperature": 0, "tint": 0, "contrast": 0})
    );
    let values = presets(&file).load().expect("load")[0].values.clone();
    assert_eq!(
        values,
        PresetValues {
            exposure: 8,
            ..PresetValues::default()
        }
    );
}

#[test]
fn an_older_build_keeps_the_versions_value_by_value() {
    let root = TempRoot::new("edits-versions");
    let file = root.path().join("edits.json");
    let now = store(&file);
    let bright = EditRecipe {
        exposure: 40,
        develop: DevelopTone {
            highlights: -40,
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };
    now.add_version(PHOTO, print(b"one"), "Warm", &bright).expect("add");
    now.add_version(PHOTO, print(b"one"), "Removed", &EditRecipe::default())
        .expect("add");
    now.set_version_removed(PHOTO, print(b"one"), 3, true).expect("remove");
    let kept = json_of(&file)["versions"].clone();

    let older = previous_store(&file);
    let recipe = previous_recipe(&bright);
    older.save(PHOTO, previous_print(b"one"), &recipe).expect("save");
    older.save(OTHER, previous_print(b"two"), &recipe).expect("save");

    assert_eq!(json_of(&file)["versions"], kept);
}

#[test]
fn a_reader_without_local_adjustments_refuses_them_and_keeps_their_key() {
    let root = TempRoot::new("edit-previous");
    let file = root.path().join("edits.json");
    let key = LocalsKey::of(b"masks");
    let recipe = EditRecipe {
        exposure: 10,
        ..EditRecipe::default()
    };
    store(&file)
        .save_with(PHOTO, print(b"one"), &recipe, LocalsChange::Set(key))
        .expect("save");
    let before = text(&file);
    let older = previous_store(&file);

    let book = older.load().expect("previous load");
    let identity = previous::store::identify(&mut Cursor::new(b"one")).expect("identity");
    assert_eq!(
        book.find(PHOTO, &identity, &|_| true),
        previous::store::Match::Unreadable
    );
    let reset = older.save(PHOTO, previous_print(b"one"), &old::EditRecipe::default());
    assert!(reset.is_err(), "{reset:?}");
    assert_eq!(text(&file), before);

    older
        .save(OTHER, previous_print(b"two"), &previous_recipe(&recipe))
        .expect("save another photo");

    let entry = json_of(&file)["edits"][0].clone();
    assert_eq!(entry["develop"], json!({"locals": key.to_hex(), "process": 2}));
}

#[test]
fn a_reader_without_sensor_development_refuses_a_photo_that_uses_it() {
    let root = TempRoot::new("edit-previous-raw");
    let file = root.path().join("edits.json");
    let recipe = EditRecipe {
        raw: RawRecipe {
            source: 1,
            exposure: 50,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    };
    store(&file).save(PHOTO, print(b"one"), &recipe).expect("save");
    let before = text(&file);
    assert_eq!(
        json_of(&file)["edits"][0]["develop"],
        json!({"raw_source": 1, "raw_exposure": 50, "process": 3})
    );
    let older = previous_store(&file);

    let book = older.load().expect("previous load");
    let identity = previous::store::identify(&mut Cursor::new(b"one")).expect("identity");
    assert_eq!(
        book.find(PHOTO, &identity, &|_| true),
        previous::store::Match::Unreadable
    );
    let reset = older.save(PHOTO, previous_print(b"one"), &old::EditRecipe::default());
    assert!(reset.is_err(), "{reset:?}");
    assert_eq!(text(&file), before);
}

#[test]
fn a_reader_without_camera_calibration_refuses_a_photo_that_uses_it() {
    let root = TempRoot::new("edit-previous-calibration");
    let file = root.path().join("edits.json");
    let recipe = EditRecipe {
        develop: DevelopTone {
            calibration: Calibration {
                red_hue: 20,
                ..Calibration::default()
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };
    store(&file).save(PHOTO, print(b"one"), &recipe).expect("save");
    let before = text(&file);
    let older = previous_store(&file);

    let book = older.load().expect("previous load");
    let identity = previous::store::identify(&mut Cursor::new(b"one")).expect("identity");
    assert_eq!(
        book.find(PHOTO, &identity, &|_| true),
        previous::store::Match::Unreadable
    );
    let reset = older.save(PHOTO, previous_print(b"one"), &old::EditRecipe::default());
    assert!(reset.is_err(), "{reset:?}");
    assert_eq!(text(&file), before);
}

/// Local adjustments, lens corrections and presence values on top of [`everything`].
fn everything_and_newer() -> EditRecipe {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 0, y: 50_000 },
        },
        range: None,
        tone: MaskTone {
            exposure: -50,
            ..MaskTone::default()
        },
    };
    let before = everything();
    EditRecipe {
        develop: DevelopTone {
            presence: Presence {
                clarity: 40,
                dehaze: -25,
                texture: 60,
            },
            ..before.develop
        },
        lens: LensRecipe {
            distortion: 70,
            ca_red: -20,
            ca_blue: 30,
            falloff: 60,
            falloff_mid: -10,
            defringe: 50,
            database: 1,
        },
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..before
    }
}

#[test]
fn a_recipe_with_every_value_survives_the_store_and_a_preset_takes_all_but_lens_and_masks() {
    let root = TempRoot::new("edit-previous");
    let recipe = everything_and_newer();
    let masks = recipe.locals.clone().expect("masks");
    let folder = LocalStore::new(Arc::new(PhysicalFileSystem), root.path().join("edit-locals"));
    let key = folder.put(&masks).expect("put");
    let file = root.path().join("edits.json");

    store(&file)
        .save_with(PHOTO, print(b"a"), &recipe, LocalsChange::Set(key))
        .expect("save");

    let book = store(&file).load().expect("load");
    let entry = book.entry(PHOTO).expect("entry");
    assert_eq!(entry.recipe, recipe.without_locals());
    assert_eq!(entry.locals, Some(key));
    assert_eq!(folder.get(key).expect("get"), *masks);

    let file = root.path().join("presets.json");
    presets(&file)
        .save("All", PresetValues::of(&recipe), None)
        .expect("save preset");

    let develop = json_of(&file)["presets"][0]["develop"].clone();
    let keys = develop.as_object().expect("an object");
    assert!(
        !keys
            .keys()
            .any(|key| key.starts_with("lens") || key == "locals" || key == "process"),
        "{develop}"
    );
    assert_eq!(develop["stamp"]["fields"], 4);
    let target = EditRecipe {
        lens: LensRecipe {
            distortion: 7,
            ..LensRecipe::default()
        },
        ..EditRecipe::default()
    };
    let applied = presets(&file).load().expect("load")[0].values.apply_to(&target);
    assert_eq!(
        applied,
        EditRecipe {
            crop: None,
            geometry: Geometry::default(),
            lens: target.lens,
            locals: None,
            ..recipe
        }
    );
}

#[test]
fn the_previous_reader_refuses_the_masks_and_keeps_the_other_newer_values() {
    let root = TempRoot::new("edit-previous");
    let file = root.path().join("edits.json");
    let recipe = everything_and_newer();
    let save = |change| {
        store(&file)
            .save_with(PHOTO, print(b"a"), &recipe, change)
            .expect("save");
    };
    save(LocalsChange::Set(LocalsKey::of(b"masks")));
    let before = text(&file);
    let older = previous_store(&file);
    let identity = previous::store::identify(&mut Cursor::new(b"a")).expect("identity");

    let book = older.load().expect("previous load");
    assert_eq!(
        book.find(PHOTO, &identity, &|_| true),
        previous::store::Match::Unreadable
    );
    let refused = older.save(PHOTO, previous_print(b"a"), &previous_recipe(&recipe));
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(text(&file), before);

    // Without the masks it shows and changes what it knows and leaves the lens and presence values.
    save(LocalsChange::Clear);
    let book = older.load().expect("previous load");
    assert_eq!(book.entry(PHOTO).expect("entry").recipe, previous_recipe(&recipe));
    let theirs = old::EditRecipe {
        exposure: 1,
        ..previous_recipe(&recipe)
    };
    older.save(PHOTO, previous_print(b"a"), &theirs).expect("previous save");

    let book = store(&file).load().expect("load");
    let expected = EditRecipe {
        exposure: 1,
        ..recipe.without_locals()
    };
    assert_eq!(book.entry(PHOTO).expect("entry").recipe, expected);
}

fn curved() -> EditRecipe {
    EditRecipe {
        exposure: 3,
        develop: DevelopTone {
            curves: Some(Arc::new(Curves {
                all: PointCurve(vec![(0, 500), (10_000, 9500)]),
                blue: PointCurve(vec![(0, 0), (5000, 6000)]),
                ..Curves::default()
            })),
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    }
}

#[test]
fn the_previous_build_keeps_the_free_points_through_save_and_reset() {
    let root = TempRoot::new("edit-previous-curves");
    let file = root.path().join("edits.json");
    store(&file).save(PHOTO, print(b"a"), &curved()).expect("save");
    let older = previous_store(&file);

    let theirs = old::EditRecipe {
        develop: old::DevelopTone {
            curve: [4, 5, 6],
            ..old::DevelopTone::default()
        },
        ..old::EditRecipe::default()
    };
    older.save(PHOTO, previous_print(b"a"), &theirs).expect("previous save");

    // The points win over the curve it wrote.
    let book = store(&file).load().expect("load");
    let expected = EditRecipe {
        exposure: 0,
        ..curved()
    };
    assert_eq!(
        book.entry(PHOTO).map(|entry| entry.recipe.clone()),
        Some(expected.clone())
    );

    older
        .save(PHOTO, previous_print(b"a"), &old::EditRecipe::default())
        .expect("previous reset");
    let book = store(&file).load().expect("load");
    assert_eq!(book.entry(PHOTO).map(|entry| entry.recipe.clone()), Some(expected));
}

#[test]
fn the_previous_build_keeps_the_colour_grading_through_save_and_reset() {
    let root = TempRoot::new("edit-previous-grading");
    let file = root.path().join("edits.json");
    let graded = EditRecipe {
        exposure: 3,
        develop: DevelopTone {
            grading: Grading {
                hue: [30, 0, 210, 0],
                saturation: [80, 0, 40, 0],
                luminance: [0, -30, 0, 10],
                blending: 20,
                balance: -35,
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };
    store(&file).save(PHOTO, print(b"a"), &graded).expect("save");
    let older = previous_store(&file);

    older
        .save(PHOTO, previous_print(b"a"), &old::EditRecipe::default())
        .expect("previous reset");

    let book = store(&file).load().expect("load");
    let expected = EditRecipe { exposure: 0, ..graded };
    assert_eq!(book.entry(PHOTO).map(|entry| entry.recipe.clone()), Some(expected));
}

#[test]
fn the_previous_build_keeps_the_grain_through_save_and_reset() {
    let root = TempRoot::new("edit-previous-grain");
    let file = root.path().join("edits.json");
    let grained = EditRecipe {
        exposure: 3,
        develop: DevelopTone {
            grain: Grain {
                amount: 40,
                size: 10,
                roughness: -10,
                seed: 1234,
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };
    store(&file).save(PHOTO, print(b"a"), &grained).expect("save");
    let older = previous_store(&file);

    older
        .save(PHOTO, previous_print(b"a"), &old::EditRecipe::default())
        .expect("previous reset");

    let book = store(&file).load().expect("load");
    let expected = EditRecipe { exposure: 0, ..grained };
    assert_eq!(book.entry(PHOTO).map(|entry| entry.recipe.clone()), Some(expected));
}

#[test]
fn a_preset_with_free_points_replaced_by_the_previous_build_has_its_curve() {
    let root = TempRoot::new("edit-previous-curves");
    let file = root.path().join("presets.json");
    presets(&file)
        .save("Warm", PresetValues::of(&curved()), None)
        .expect("save");

    let older = previous_presets(&file);
    let loaded = older.load().expect("previous load");
    let replacement = PreviousValues {
        exposure: 8,
        develop: old::DevelopTone {
            curve: [4, 5, 6],
            ..old::DevelopTone::default()
        },
        ..PreviousValues::default()
    };
    older.save("Warm", replacement, loaded.first()).expect("replace");

    let values = presets(&file).load().expect("load")[0].values.clone();
    assert_eq!((values.develop.curve, values.develop.curves), ([4, 5, 6], None));
}
