//! `export.json` (`docs/LIGHTROOM-PLAN.md`, E4) on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{
    ExportChanges, ExportOptions, ExportPreset, ExportSaveOutcome, ExportSettings, ExportStore, ExportTarget,
    MAX_PRESETS, MAX_WATERMARK_TEXT, Sharpening, Upscale, Watermark, WatermarkAnchor, WatermarkSource,
};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

struct Fixture {
    /// Removes the folder at the end of the test.
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("export-settings");
        let file = root.path().join("data").join("export.json");
        Self { _root: root, file }
    }

    fn with(text: &str) -> Self {
        let fixture = Self::new();
        fs::create_dir_all(fixture.file.parent().expect("folder")).expect("folder");
        fs::write(&fixture.file, text).expect("export.json");
        fixture
    }

    fn store(&self) -> ExportStore {
        ExportStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.file).expect("export.json")).expect("JSON")
    }
}

fn web() -> ExportOptions {
    ExportOptions {
        format: ExportFormat::Jpeg,
        quality: 85,
        longest_side: Some(2048),
        watermark: None,
        upscale: None,
        target: Default::default(),
        sharpening: Default::default(),
        keywords_rating: false,
        keep_location: false,
    }
}

fn print() -> ExportOptions {
    ExportOptions {
        format: ExportFormat::Tiff16,
        quality: 100,
        longest_side: None,
        watermark: None,
        upscale: None,
        target: Default::default(),
        sharpening: Default::default(),
        keywords_rating: false,
        keep_location: false,
    }
}

fn preset(name: &str, options: ExportOptions) -> ExportPreset {
    ExportPreset {
        name: name.to_owned(),
        options,
    }
}

#[test]
fn a_read_without_a_file_gives_the_defaults_and_makes_nothing() {
    let fixture = Fixture::new();

    assert_eq!(fixture.store().load().expect("load"), ExportSettings::default());
    assert!(!fixture.store().delete_preset("Web").expect("delete"));
    fixture.store().remember(ExportChanges::default()).expect("nothing");

    assert!(!fixture.file.parent().expect("folder").exists());
}

#[test]
fn the_last_options_and_the_presets_round_trip() {
    let fixture = Fixture::new();
    let store = fixture.store();

    store.remember(ExportChanges::all(print())).expect("remember");
    assert_eq!(
        store.save_preset("  Web ", web(), None).expect("save"),
        ExportSaveOutcome::Saved
    );

    let loaded = fixture.store().load().expect("load");
    assert_eq!(loaded.last, print());
    assert_eq!(loaded.presets, [preset("Web", web())]);
    assert_eq!(
        fixture.json(),
        json!({
            "version": 1,
            "last": {"format": "tiff16", "quality": 100, "longest_side": 0},
            "presets": [{"name": "Web", "format": "jpeg", "quality": 85, "longest_side": 2048}],
        })
    );
}

#[test]
fn a_change_of_one_value_keeps_the_others() {
    let fixture = Fixture::with(r#"{"version":1,"last":{"format":"tiff8","longest_side":1600}}"#);
    let quality = ExportChanges {
        quality: Some(75),
        ..ExportChanges::default()
    };

    fixture.store().remember(quality).expect("remember");

    assert_eq!(
        fixture.json()["last"],
        json!({"format": "tiff8", "quality": 75, "longest_side": 1600})
    );
}

#[test]
fn numbers_are_clamped_and_missing_values_are_the_defaults() {
    let fixture = Fixture::with(
        r#"{"version":1,"presets":[
            {"name":"low","quality":-5,"longest_side":3},
            {"name":"high","quality":18446744073709551615,"longest_side":18446744073709551615},
            {"name":"negative","longest_side":-1},
            {"name":"bare"}]}"#,
    );

    let loaded = fixture.store().load().expect("load");

    let options = |quality, longest_side| ExportOptions {
        format: ExportFormat::Jpeg,
        quality,
        longest_side,
        watermark: None,
        upscale: None,
        target: Default::default(),
        sharpening: Default::default(),
        keywords_rating: false,
        keep_location: false,
    };
    assert_eq!(loaded.last, ExportOptions::default());
    assert_eq!(
        loaded.presets,
        [
            preset("low", options(1, Some(16))),
            preset("high", options(100, Some(65_535))),
            preset("negative", options(92, None)),
            preset("bare", options(92, None)),
        ]
    );
}

#[test]
fn unknown_keys_survive_a_rewrite() {
    let fixture = Fixture::with(
        r#"{"version":1,"other":7,"last":{"format":"jpeg","future":"a"},
            "presets":[{"name":"Web","format":"jpeg","quality":85,"longest_side":2048,"watermark":{"text":"b"}}]}"#,
    );
    let store = fixture.store();

    store.remember(ExportChanges::all(print())).expect("remember");
    let old = preset("Web", web());
    store.save_preset("web", print(), Some(&old)).expect("save");

    let written = fixture.json();
    assert_eq!(written["other"], json!(7));
    assert_eq!(written["last"]["future"], json!("a"));
    assert_eq!(written["presets"][0]["watermark"], json!({"text": "b"}));
    assert_eq!(written["presets"][0]["name"], json!("web"));
    assert_eq!(written["presets"][0]["format"], json!("tiff16"));
}

#[test]
fn an_unknown_format_hides_the_preset_and_it_is_never_replaced_or_deleted() {
    let fixture = Fixture::with(
        r#"{"version":1,"last":{"format":"avif","quality":50},
            "presets":[{"name":"New","format":"avif"},{"name":"Web","format":"jpeg","quality":85,"longest_side":2048}]}"#,
    );
    let store = fixture.store();

    let loaded = store.load().expect("load");
    assert_eq!(loaded.last, ExportOptions::default());
    assert_eq!(loaded.presets, [preset("Web", web())]);

    assert!(matches!(store.save_preset("new", web(), None), Err(StoreError::Newer)));
    assert!(matches!(store.delete_preset("NEW"), Err(StoreError::Newer)));
    assert!(store.delete_preset("web").expect("delete"));
    assert_eq!(fixture.json()["presets"], json!([{"name": "New", "format": "avif"}]));
    assert_eq!(fixture.json()["last"], json!({"format": "avif", "quality": 50}));

    // A choice over an unknown format writes a whole entry, or it would be hidden too.
    let quality = ExportChanges {
        quality: Some(75),
        ..ExportChanges::default()
    };
    store.remember(quality).expect("remember");
    assert_eq!(
        fixture.json()["last"],
        json!({"format": "jpeg", "quality": 75, "longest_side": 0})
    );
}

#[test]
fn a_damaged_or_newer_file_is_never_written() {
    for (text, newer) in [
        ("not json", false),
        (r#"{"version":1,"last":5}"#, false),
        (r#"{"version":1,"last":{"quality":"high"}}"#, false),
        (r#"{"version":1,"presets":[{"format":"jpeg"}]}"#, false),
        (r#"{"version":2,"last":{}}"#, true),
    ] {
        let fixture = Fixture::with(text);
        let store = fixture.store();
        let expected = |error: StoreError| match error {
            StoreError::Newer => newer,
            StoreError::Damaged => !newer,
            _ => false,
        };

        assert!(expected(store.load().expect_err(text)), "{text}");
        assert!(
            expected(store.remember(ExportChanges::all(web())).expect_err(text)),
            "{text}"
        );
        assert!(expected(store.save_preset("a", web(), None).expect_err(text)), "{text}");
        assert!(expected(store.delete_preset("a").expect_err(text)), "{text}");

        assert_eq!(fs::read_to_string(&fixture.file).expect("file"), text);
    }
}

#[test]
fn a_name_is_compared_without_case_and_replaced_only_when_asked() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.save_preset("Web", web(), None).expect("save");
    let stored = preset("Web", web());

    assert_eq!(
        store.save_preset("Web", web(), None).expect("same"),
        ExportSaveOutcome::Unchanged
    );
    assert_eq!(
        store.save_preset("WEB", print(), None).expect("taken"),
        ExportSaveOutcome::NameTaken(stored.clone())
    );
    let stale = preset("Web", print());
    assert_eq!(
        store.save_preset("WEB", print(), Some(&stale)).expect("stale"),
        ExportSaveOutcome::NameTaken(stored.clone())
    );
    for name in ["", "   ", "a\nb"] {
        assert_eq!(
            store.save_preset(name, web(), None).expect("name"),
            ExportSaveOutcome::InvalidName
        );
    }
    assert_eq!(
        store.save_preset("WEB", print(), Some(&stored)).expect("replace"),
        ExportSaveOutcome::Saved
    );
    assert_eq!(store.load().expect("load").presets, [preset("WEB", print())]);
    assert!(store.delete_preset("web").expect("delete"));
    assert!(!store.delete_preset("web").expect("gone"));
    assert!(store.load().expect("load").presets.is_empty());
}

#[test]
fn the_fifty_first_preset_is_refused_and_a_replace_still_works() {
    let fixture = Fixture::new();
    let store = fixture.store();
    for index in 0..MAX_PRESETS {
        store.save_preset(&format!("p{index}"), web(), None).expect("save");
    }

    assert_eq!(
        store.save_preset("one more", web(), None).expect("full"),
        ExportSaveOutcome::Full
    );
    assert_eq!(
        store
            .save_preset("p0", print(), Some(&preset("p0", web())))
            .expect("replace"),
        ExportSaveOutcome::Saved
    );
    assert_eq!(store.load().expect("load").presets.len(), 50);
}

fn text_mark() -> Watermark {
    Watermark {
        source: WatermarkSource::Text {
            text: "Ảnh của tôi".to_owned(),
            white: false,
            shadow: false,
        },
        anchor: WatermarkAnchor::TopCenter,
        size: 7,
        opacity: 80,
        margin: 5,
    }
}

fn picture_mark() -> Watermark {
    Watermark {
        source: WatermarkSource::Image {
            path: r"C:\logos\me.png".to_owned(),
        },
        anchor: WatermarkAnchor::MiddleLeft,
        size: 35,
        opacity: 100,
        margin: 0,
    }
}

fn marked(mark: Watermark) -> ExportOptions {
    ExportOptions {
        watermark: Some(Arc::new(mark)),
        ..web()
    }
}

#[test]
fn a_watermark_round_trips_and_keeps_its_values_when_switched_off() {
    let fixture = Fixture::new();
    let store = fixture.store();

    store
        .remember(ExportChanges::all(marked(text_mark())))
        .expect("remember");
    store.save_preset("Logo", marked(picture_mark()), None).expect("save");

    let loaded = fixture.store().load().expect("load");
    assert_eq!(loaded.last, marked(text_mark()));
    assert_eq!(loaded.presets, [preset("Logo", marked(picture_mark()))]);
    let mut stored = json!({
        "on": true, "kind": "text", "text": "Ảnh của tôi", "color": "black", "shadow": false,
        "anchor": "tc", "text_size": 7, "opacity": 80, "margin": 5,
    });
    assert_eq!(fixture.json()["last"]["watermark"], stored);
    assert_eq!(
        fixture.json()["presets"][0]["watermark"],
        json!({
            "on": true, "kind": "image", "image": r"C:\logos\me.png",
            "anchor": "ml", "image_size": 35, "opacity": 100, "margin": 0,
        })
    );

    let off = ExportChanges {
        watermark: Some(None),
        ..ExportChanges::default()
    };
    store.remember(off).expect("off");

    assert_eq!(fixture.store().load().expect("load").last, web());
    stored["on"] = json!(false);
    assert_eq!(fixture.json()["last"]["watermark"], stored);

    // The other kind keeps the values of this one.
    let on = ExportChanges {
        watermark: Some(Some(Arc::new(picture_mark()))),
        ..ExportChanges::default()
    };
    store.remember(on).expect("on");
    let written = fixture.json();
    assert_eq!(written["last"]["watermark"]["kind"], json!("image"));
    assert_eq!(written["last"]["watermark"]["text"], json!("Ảnh của tôi"));
    assert_eq!(written["last"]["watermark"]["text_size"], json!(7));
}

#[test]
fn every_anchor_is_read_back() {
    for anchor in WatermarkAnchor::ALL {
        assert_eq!(WatermarkAnchor::parse(anchor.key()), Some(anchor));
    }
    assert_eq!(WatermarkAnchor::parse("middle"), None);
}

#[test]
fn a_watermark_has_defaults_and_its_numbers_are_clamped() {
    let fixture = Fixture::with(
        r#"{"version":1,"last":{"watermark":{"on":true,"text":"  Me  "}},"presets":[
            {"name":"big","watermark":{"on":true,"text":"a","text_size":99,"opacity":500,"margin":99}},
            {"name":"small","watermark":{"on":true,"kind":"image","image":"l.png","image_size":-3,"opacity":0,"margin":-1}}]}"#,
    );

    let loaded = fixture.store().load().expect("load");

    let text = |text: &str, size, opacity, margin| Watermark {
        source: WatermarkSource::Text {
            text: text.to_owned(),
            white: true,
            shadow: true,
        },
        anchor: WatermarkAnchor::BottomRight,
        size,
        opacity,
        margin,
    };
    assert_eq!(loaded.last.watermark.as_deref(), Some(&text("Me", 4, 60, 3)));
    assert_eq!(
        loaded.presets[0].options.watermark.as_deref(),
        Some(&text("a", 20, 100, 20))
    );
    let picture = loaded.presets[1].options.watermark.as_deref().expect("a watermark");
    assert_eq!((picture.size, picture.opacity, picture.margin), (1, 1, 0));
}

#[test]
fn a_watermark_with_nothing_to_draw_is_none() {
    let longest = "ă".repeat(MAX_WATERMARK_TEXT);
    let mut mark = text_mark();
    for (text, drawn) in [
        (longest.clone(), true),
        (format!("{longest}a"), false),
        ("   ".to_owned(), false),
        ("a\nb".to_owned(), false),
    ] {
        mark.source = WatermarkSource::Text {
            text: text.clone(),
            white: true,
            shadow: true,
        };
        assert_eq!(mark.clamped().is_some(), drawn, "{text:?}");
    }
    mark.source = WatermarkSource::Image { path: String::new() };
    assert_eq!(mark.clamped(), None);
    assert_eq!(marked(mark).clamped().watermark, None);
}

#[test]
fn an_unknown_kind_is_off_in_last_and_hides_the_preset() {
    let text = r#"{"version":1,"last":{"quality":50,"watermark":{"on":true,"kind":"qr"}},"presets":[
        {"name":"New","watermark":{"on":true,"kind":"qr"}},
        {"name":"Far","watermark":{"on":true,"text":"a","anchor":"xx"}}]}"#;
    let fixture = Fixture::with(text);
    let store = fixture.store();

    let loaded = store.load().expect("load");

    assert_eq!(loaded.last.quality, 50);
    assert_eq!(loaded.last.watermark, None);
    assert!(loaded.presets.is_empty());
    assert!(matches!(store.save_preset("new", web(), None), Err(StoreError::Newer)));
    assert!(matches!(store.delete_preset("far"), Err(StoreError::Newer)));
    let quality = ExportChanges {
        quality: Some(75),
        ..ExportChanges::default()
    };
    store.remember(quality).expect("remember");
    assert_eq!(fixture.json()["last"]["watermark"], json!({"on": true, "kind": "qr"}));
}

#[test]
fn a_watermark_that_is_on_with_nothing_to_draw_is_not_read_as_none() {
    let long = "a".repeat(MAX_WATERMARK_TEXT + 1);
    let text = format!(
        r#"{{"version":1,"last":{{"watermark":{{"on":true,"text":"{long}"}}}},"presets":[
        {{"name":"Empty","watermark":{{"on":true,"kind":"image"}}}},
        {{"name":"Off","watermark":{{"on":false,"text":""}}}}]}}"#
    );
    let fixture = Fixture::with(&text);

    let loaded = fixture.store().load().expect("load");

    let mark = loaded.last.watermark.expect("kept, so that the export is refused");
    assert_eq!(mark.clamped(), None);
    assert_eq!(loaded.presets, [preset("Off", ExportOptions::default())]);
    assert!(matches!(fixture.store().delete_preset("Empty"), Err(StoreError::Newer)));
    let changes = ExportChanges {
        quality: Some(50),
        ..ExportChanges::default()
    };
    fixture.store().remember(changes).expect("remember");
    assert_eq!(fixture.json()["last"]["watermark"], json!({"on": true, "text": long}));
}

#[test]
fn a_watermark_of_another_shape_is_damaged() {
    for watermark in [r#""a""#, r#"{"on":1}"#, r#"{"text":5}"#, r#"{"opacity":"half"}"#] {
        let fixture = Fixture::with(&format!(r#"{{"version":1,"last":{{"watermark":{watermark}}}}}"#));

        assert!(
            matches!(fixture.store().load(), Err(StoreError::Damaged)),
            "{watermark}"
        );
    }
}

#[test]
fn a_watermark_that_is_switched_off_is_still_offered_as_set_up() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let mark = Arc::new(Watermark {
        source: WatermarkSource::Text {
            text: "Me".to_owned(),
            white: true,
            shadow: true,
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 4,
        opacity: 60,
        margin: 3,
    });
    let watermark = |value| ExportChanges {
        watermark: Some(value),
        ..ExportChanges::default()
    };

    store.remember(watermark(Some(Arc::clone(&mark)))).expect("on");
    assert_eq!(store.load().expect("load").mark, Some(Arc::clone(&mark)));
    store.remember(watermark(None)).expect("off");

    let read = store.load().expect("load");
    assert_eq!(read.last.watermark, None);
    assert_eq!(read.mark, Some(mark));
}

#[test]
fn a_watermark_with_nothing_to_draw_is_not_set_up() {
    let fixture = Fixture::with(r#"{"version":1,"last":{"watermark":{"on":false,"kind":"text","text":""}}}"#);

    assert_eq!(fixture.store().load().expect("load").mark, None);
}

fn enlarged(upscale: Upscale) -> ExportOptions {
    ExportOptions {
        upscale: Some(upscale),
        ..ExportOptions::default()
    }
}

#[test]
fn the_enlargement_is_stored_as_its_factor_and_removed_when_switched_off() {
    let fixture = Fixture::new();
    let store = fixture.store();

    for (upscale, factor) in [(Upscale::X2, 2), (Upscale::X4, 4)] {
        store.remember(ExportChanges::all(enlarged(upscale))).expect("remember");
        assert_eq!(fixture.json()["last"]["upscale"], json!(factor));
        assert_eq!(store.load().expect("load").last, enlarged(upscale));
    }

    store
        .remember(ExportChanges::all(ExportOptions::default()))
        .expect("off");
    assert_eq!(fixture.json()["last"].get("upscale"), None);
}

#[test]
fn choosing_a_longest_side_or_an_enlargement_clears_the_other() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let side = ExportChanges {
        longest_side: Some(Some(2048)),
        ..ExportChanges::default()
    };
    let upscale = ExportChanges {
        upscale: Some(Some(Upscale::X2)),
        ..ExportChanges::default()
    };

    assert_eq!(side.over(enlarged(Upscale::X4)).upscale, None);
    assert_eq!(upscale.over(web()).longest_side, None);
    assert_eq!(side.clone().then(upscale.clone()).longest_side, Some(None));
    assert_eq!(upscale.clone().then(side.clone()).upscale, Some(None));

    store.remember(upscale).expect("enlarge");
    store.remember(side).expect("side");
    let last = fixture.json()["last"].clone();
    assert_eq!(last.get("upscale"), None);
    assert_eq!(last["longest_side"], json!(2048));
}

#[test]
fn a_stored_pair_prefers_the_longest_side() {
    let fixture = Fixture::with(r#"{"version":1,"last":{"longest_side":1600,"upscale":2}}"#);

    let last = fixture.store().load().expect("load").last;

    assert_eq!((last.longest_side, last.upscale), (Some(1600), None));
}

#[test]
fn an_unknown_enlargement_reads_as_an_unknown_format_does() {
    let fixture = Fixture::with(
        r#"{"version":1,"last":{"quality":50,"upscale":3},
            "presets":[{"name":"Big","upscale":8},{"name":"Two","upscale":2}]}"#,
    );

    let loaded = fixture.store().load().expect("load");

    assert_eq!(loaded.last, ExportOptions::default());
    assert_eq!(loaded.presets, [preset("Two", enlarged(Upscale::X2))]);
    assert!(matches!(fixture.store().delete_preset("Big"), Err(StoreError::Newer)));
}

#[test]
fn a_format_that_is_never_enlarged_keeps_the_choice_without_using_it() {
    for format in ExportFormat::ALL {
        let options = ExportOptions {
            format,
            ..enlarged(Upscale::X2)
        };
        let used = matches!(format, ExportFormat::Jpeg | ExportFormat::Png8 | ExportFormat::Tiff8);
        assert_eq!(options.effective_upscale(), used.then_some(Upscale::X2), "{format:?}");
        assert_eq!(options.clone().clamped().upscale, Some(Upscale::X2), "{format:?}");
    }
}

#[test]
fn the_name_pattern_and_folder_round_trip_and_an_old_file_has_neither() {
    let fixture = Fixture::with(r#"{"version":1,"last":{"format":"jpeg","quality":85}}"#);
    assert_eq!(
        fixture.store().load().expect("load").last.target,
        ExportTarget::default()
    );

    let chosen = ExportOptions {
        target: ExportTarget {
            name_pattern: Some(" {date}_{name} ".to_owned()),
            folder: Some(r"D:\out".to_owned()),
        },
        ..web()
    };
    fixture
        .store()
        .remember(ExportChanges::all(chosen.clone()))
        .expect("remember");
    assert_eq!(fixture.json()["last"]["name_pattern"], json!("{date}_{name}"));
    assert_eq!(fixture.json()["last"]["folder"], json!(r"D:\out"));
    assert_eq!(fixture.store().load().expect("load").last, chosen.clamped());

    // A change of something else keeps them; choosing the defaults removes the keys.
    let quality = ExportChanges {
        quality: Some(70),
        ..ExportChanges::default()
    };
    fixture.store().remember(quality).expect("remember");
    assert_eq!(fixture.json()["last"]["folder"], json!(r"D:\out"));
    fixture.store().remember(ExportChanges::all(web())).expect("remember");
    assert_eq!(
        fixture.json()["last"],
        json!({"format": "jpeg", "quality": 85, "longest_side": 2048})
    );
}

#[test]
fn a_stored_pattern_that_cannot_be_used_is_kept_and_a_wrong_type_is_damage() {
    let kept = Fixture::with(r#"{"version":1,"last":{"name_pattern":"a/b"}}"#);
    let target = kept.store().load().expect("load").last.target;
    assert_eq!(target.name_pattern.as_deref(), Some("a/b"));

    let damaged = Fixture::with(r#"{"version":1,"last":{"folder":5}}"#);
    assert!(damaged.store().load().is_err());
}

#[test]
fn the_sharpening_and_the_keywords_choice_round_trip_and_an_old_file_has_neither() {
    let old = Fixture::with(r#"{"version":1,"last":{"quality":85},"presets":[{"name":"Web","quality":85}]}"#);
    let loaded = old.store().load().expect("load");
    assert_eq!(loaded.last.sharpening, Sharpening::None);
    assert!(!loaded.last.keywords_rating);
    assert_eq!(loaded.presets.len(), 1);

    let fixture = Fixture::new();
    for (sharpening, key) in [
        (Sharpening::Screen, "screen"),
        (Sharpening::MattePaper, "matte"),
        (Sharpening::GlossyPaper, "glossy"),
    ] {
        let chosen = ExportOptions {
            sharpening,
            keywords_rating: true,
            ..web()
        };
        fixture
            .store()
            .remember(ExportChanges::all(chosen.clone()))
            .expect("remember");
        assert_eq!(fixture.json()["last"]["sharpening"], json!(key));
        assert_eq!(fixture.json()["last"]["keywords_rating"], json!(true));
        assert_eq!(fixture.store().load().expect("load").last, chosen);
    }

    // A change of something else keeps both; choosing the defaults removes the keys.
    let quality = ExportChanges {
        quality: Some(70),
        ..ExportChanges::default()
    };
    fixture.store().remember(quality).expect("remember");
    assert_eq!(fixture.json()["last"]["sharpening"], json!("glossy"));
    fixture.store().remember(ExportChanges::all(web())).expect("remember");
    assert_eq!(
        fixture.json()["last"],
        json!({"format": "jpeg", "quality": 85, "longest_side": 2048})
    );
}

#[test]
fn an_unknown_sharpening_hides_the_preset_and_a_wrong_type_is_damage() {
    let newer = Fixture::with(
        r#"{"version":1,"last":{"sharpening":"film","quality":80},"presets":[{"name":"New","sharpening":"film"}]}"#,
    );
    let loaded = newer.store().load().expect("load");
    assert_eq!(loaded.last, ExportOptions::default());
    assert!(loaded.presets.is_empty());
    assert!(matches!(newer.store().delete_preset("New"), Err(StoreError::Newer)));

    for text in [
        r#"{"version":1,"last":{"sharpening":1}}"#,
        r#"{"version":1,"last":{"keywords_rating":"yes"}}"#,
    ] {
        assert!(Fixture::with(text).store().load().is_err(), "{text}");
    }
}

#[test]
fn only_a_preset_keeps_the_location_never_the_last_options() {
    let fixture = Fixture::new();
    let chosen = ExportOptions {
        keep_location: true,
        ..web()
    };

    fixture
        .store()
        .remember(ExportChanges::all(chosen.clone()))
        .expect("remember");
    fixture.store().save_preset("Here", chosen, None).expect("save");

    assert_eq!(fixture.json()["last"].get("keep_location"), None);
    assert_eq!(fixture.json()["presets"][0]["keep_location"], json!(true));
    let loaded = fixture.store().load().expect("load");
    assert!(!loaded.last.keep_location);
    assert!(loaded.presets[0].options.keep_location);
}

#[test]
fn a_location_written_into_the_last_options_by_hand_is_not_read() {
    let fixture = Fixture::with(r#"{"version":1,"last":{"keep_location":true}}"#);

    assert!(!fixture.store().load().expect("load").last.keep_location);
}
