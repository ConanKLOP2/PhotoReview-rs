//! Rust-only (E6): the model and the texts of the export options dialog.

use std::sync::Arc;

use pr_app::localization::{export_dialog_texts, export_texts};
use pr_app::viewmodels::export_dialog::{
    ExportControl, ExportDialogButton, ExportDialogError, ExportDialogModel, MarkKind, PresetStep, SIDE_CHOICES,
    SIDE_ORIGINAL, SIDE_OTHER,
};
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{
    ExportDialogRequest, ExportOptions, ExportPreset, ExportPresetChange, ExportTarget, MAX_PRESETS, Sharpening,
    Upscale, Watermark, WatermarkAnchor, WatermarkSource,
};

fn request(options: ExportOptions, presets: Vec<ExportPreset>) -> ExportDialogRequest {
    ExportDialogRequest {
        options,
        mark: None,
        upscale_offered: false,
        presets,
        language: "en".to_owned(),
        scope: "1 photo: a.jpg".to_owned(),
    }
}

fn model() -> ExportDialogModel {
    ExportDialogModel::new(&request(ExportOptions::default(), Vec::new()))
}

fn preset(name: &str, quality: i32) -> ExportPreset {
    ExportPreset {
        name: name.to_owned(),
        options: ExportOptions {
            quality,
            ..ExportOptions::default()
        },
    }
}

fn text_mark() -> Watermark {
    Watermark {
        source: WatermarkSource::Text {
            text: "Me".to_owned(),
            white: false,
            shadow: false,
        },
        anchor: WatermarkAnchor::TopLeft,
        size: 7,
        opacity: 50,
        margin: 0,
    }
}

#[test]
fn the_options_of_the_request_come_back_unchanged() {
    for options in [
        ExportOptions::default(),
        ExportOptions {
            format: ExportFormat::Tiff16,
            quality: 70,
            longest_side: Some(2048),
            watermark: Some(Arc::new(text_mark())),
            upscale: None,
            target: Default::default(),
            sharpening: Default::default(),
            keywords_rating: false,
            keep_location: false,
        },
        ExportOptions {
            longest_side: Some(1234),
            watermark: Some(Arc::new(Watermark {
                source: WatermarkSource::Image {
                    path: "C:/marks/me.png".to_owned(),
                },
                anchor: WatermarkAnchor::Center,
                size: 100,
                opacity: 1,
                margin: 20,
            })),
            ..ExportOptions::default()
        },
    ] {
        let model = ExportDialogModel::new(&request(options.clone(), Vec::new()));
        assert_eq!(model.error(), None);
        assert_eq!(model.options(), Some(options));
    }
}

#[test]
fn the_list_of_sides_maps_to_a_side() {
    let mut model = model();
    assert_eq!(model.form.side, SIDE_ORIGINAL);
    for (at, side) in SIDE_CHOICES.iter().enumerate() {
        model.form.side = at + 1;
        assert_eq!(model.options().and_then(|o| o.longest_side), Some(*side));
    }
    model.form.side = SIDE_OTHER;
    assert_eq!(model.error(), Some(ExportDialogError::Side));
    for (typed, side) in [("16", 16), (" 65535 ", 65_535)] {
        model.form.side_other = typed.to_owned();
        assert_eq!(model.options().and_then(|o| o.longest_side), Some(side), "{typed}");
    }
    for typed in ["15", "65536", "-1", "x", "1.5", ""] {
        model.form.side_other = typed.to_owned();
        assert_eq!(model.error(), Some(ExportDialogError::Side), "{typed}");
    }
}

#[test]
fn the_quality_is_checked_only_for_jpeg() {
    let mut model = model();
    for typed in ["1", "100"] {
        model.form.quality = typed.to_owned();
        assert_eq!(model.error(), None, "{typed}");
    }
    for typed in ["0", "101", "", "high"] {
        model.form.quality = typed.to_owned();
        assert_eq!(model.error(), Some(ExportDialogError::Quality), "{typed}");
        assert_eq!(model.options(), None);
    }
    model.form.format = ExportFormat::Png8;
    assert_eq!(model.options().map(|o| o.quality), Some(92));
}

#[test]
fn every_value_of_a_watermark_is_checked() {
    let mut model = model();
    model.form.opacity = "0".to_owned();
    assert_eq!(model.error(), None, "without a watermark nothing of it counts");
    model.form.mark = MarkKind::Text;
    model.form.opacity = "60".to_owned();
    assert_eq!(model.error(), Some(ExportDialogError::TextEmpty));
    model.form.text = "   ".to_owned();
    assert_eq!(model.error(), Some(ExportDialogError::TextEmpty));
    model.form.text = "a".repeat(201);
    assert_eq!(model.error(), Some(ExportDialogError::TextTooLong));
    model.form.text = "a\tb".to_owned();
    assert_eq!(model.error(), Some(ExportDialogError::TextUnusable));
    model.form.text = "a".repeat(200);
    assert_eq!(model.error(), None);

    for (kind, largest) in [(MarkKind::Text, 20), (MarkKind::Picture, 100)] {
        model.form.mark = kind;
        model.form.picture = "C:/me.png".to_owned();
        for (typed, good) in [(1, true), (largest, true), (0, false), (largest + 1, false)] {
            model.form.set_size(typed.to_string());
            let expected = (!good).then_some(ExportDialogError::Size(kind));
            assert_eq!(model.error(), expected, "{kind:?} {typed}");
        }
        model.form.set_size("1".to_owned());
    }
    for (typed, good) in [("1", true), ("100", true), ("0", false), ("101", false)] {
        model.form.opacity = typed.to_owned();
        assert_eq!(model.error(), (!good).then_some(ExportDialogError::Opacity), "{typed}");
    }
    model.form.opacity = "60".to_owned();
    for (typed, good) in [("0", true), ("20", true), ("-1", false), ("21", false)] {
        model.form.margin = typed.to_owned();
        assert_eq!(model.error(), (!good).then_some(ExportDialogError::Margin), "{typed}");
    }
    model.form.margin = "3".to_owned();
    model.form.picture.clear();
    assert_eq!(model.error(), Some(ExportDialogError::Picture));
}

#[test]
fn text_and_picture_keep_a_size_each() {
    let mut model = model();
    model.form.mark = MarkKind::Text;
    assert_eq!(model.form.size(), "4");
    model.form.set_size("9".to_owned());
    model.form.mark = MarkKind::Picture;
    assert_eq!(model.form.size(), "20");
    model.form.mark = MarkKind::Text;
    assert_eq!(model.form.size(), "9");
}

#[test]
fn dng_disables_the_size_and_the_watermark_and_keeps_them_for_later() {
    let options = ExportOptions {
        longest_side: Some(2048),
        watermark: Some(Arc::new(text_mark())),
        ..ExportOptions::default()
    };
    let mut model = ExportDialogModel::new(&request(options.clone(), Vec::new()));
    let off = [
        ExportControl::Quality,
        ExportControl::Side,
        ExportControl::SideOther,
        ExportControl::Mark,
        ExportControl::Text,
        ExportControl::Colour,
        ExportControl::Shadow,
        ExportControl::Picture,
        ExportControl::Browse,
        ExportControl::Anchor,
        ExportControl::Size,
        ExportControl::Opacity,
        ExportControl::Margin,
    ];
    model.form.side = SIDE_OTHER;
    model.form.side_other = "2048".to_owned();
    model.form.format = ExportFormat::Dng;
    for control in off {
        assert!(!model.enabled(control), "{control:?}");
    }
    assert!(model.enabled(ExportControl::Export));
    assert!(!model.shows_sixteen_note());

    // What the disabled boxes hold is not checked, and unusable values keep what was stored.
    model.form.side_other = "abc".to_owned();
    model.form.text.clear();
    assert_eq!(model.error(), None);
    let chosen = model.options().expect("options");
    assert_eq!(chosen.format, ExportFormat::Dng);
    assert_eq!(chosen.longest_side, options.longest_side);
    assert_eq!(chosen.watermark, options.watermark);

    model.form.format = ExportFormat::Jpeg;
    assert!(model.enabled(ExportControl::Side));
    assert!(model.enabled(ExportControl::Mark));
    assert_eq!(model.error(), Some(ExportDialogError::Side));
}

#[test]
fn controls_without_effect_are_disabled() {
    let mut model = model();
    for format in ExportFormat::ALL {
        model.form.format = format;
        let quality = matches!(format, ExportFormat::Jpeg | ExportFormat::JpegHdr);
        assert_eq!(model.enabled(ExportControl::Quality), quality);
        assert_eq!(model.shows_sixteen_note(), format.sixteen());
    }
    model.form.format = ExportFormat::Jpeg;
    model.form.text = "Me".to_owned();
    model.form.picture = "C:/me.png".to_owned();
    for kind in MarkKind::ALL {
        model.form.mark = kind;
        for control in [ExportControl::Text, ExportControl::Colour, ExportControl::Shadow] {
            assert_eq!(model.enabled(control), kind == MarkKind::Text, "{kind:?} {control:?}");
        }
        for control in [ExportControl::Picture, ExportControl::Browse] {
            assert_eq!(
                model.enabled(control),
                kind == MarkKind::Picture,
                "{kind:?} {control:?}"
            );
        }
        for control in [
            ExportControl::Anchor,
            ExportControl::Size,
            ExportControl::Opacity,
            ExportControl::Margin,
        ] {
            assert_eq!(model.enabled(control), kind != MarkKind::None, "{kind:?} {control:?}");
        }
    }
    assert!(!model.enabled(ExportControl::SideOther));
    model.form.side = SIDE_OTHER;
    assert!(model.enabled(ExportControl::SideOther));
    assert!(!model.enabled(ExportControl::Export));
    assert!(!model.enabled(ExportControl::SaveSettings));
    model.form.side = SIDE_ORIGINAL;
    assert!(model.enabled(ExportControl::Export));
    assert!(model.enabled(ExportControl::SaveSettings));
    assert!(!model.enabled(ExportControl::SavePreset));
    assert!(!model.enabled(ExportControl::DeletePreset));
}

#[test]
fn choosing_a_preset_shows_it() {
    let web = ExportPreset {
        name: "Web".to_owned(),
        options: ExportOptions {
            longest_side: Some(1600),
            watermark: Some(Arc::new(text_mark())),
            ..ExportOptions::default()
        },
    };
    let presets = vec![web.clone(), preset("Plain", 80)];
    let mut model = ExportDialogModel::new(&request(ExportOptions::default(), presets));
    assert!(model.choose_preset(0));
    assert_eq!(model.form.name, "Web");
    assert_eq!(model.named_preset(), Some(0));
    assert_eq!(model.options(), Some(web.options));
    assert!(model.choose_preset(1));
    assert_eq!(model.form.mark, MarkKind::None);
    assert_eq!(model.form.text, "Me", "the typed values of the watermark stay");
    assert_eq!(model.options().map(|o| o.quality), Some(80));
    assert!(!model.choose_preset(2));
}

#[test]
fn a_preset_is_saved_replaced_and_left_unchanged() {
    let mut model = model();
    model.form.name = "  Web ".to_owned();
    assert!(model.enabled(ExportControl::SavePreset));
    assert_eq!(model.save_preset(false), PresetStep::Saved);
    assert_eq!(model.save_preset(false), PresetStep::Unchanged);
    let first = model.presets()[0].clone();
    assert_eq!(first.name, "Web");

    model.form.name = "WEB".to_owned();
    model.form.quality = "50".to_owned();
    assert_eq!(model.save_preset(false), PresetStep::AskReplace("Web".to_owned()));
    assert_eq!(model.presets()[0], first);
    assert_eq!(model.save_preset(true), PresetStep::Saved);
    assert_eq!(model.presets().len(), 1);
    assert_eq!(model.presets()[0].name, "WEB");

    let result = model.result(ExportDialogButton::Cancel).expect("presets were saved");
    assert_eq!(result.options, ExportOptions::default());
    assert!(!result.run);
    assert_eq!(
        result.preset_changes,
        vec![
            ExportPresetChange::Save {
                name: "Web".to_owned(),
                options: first.options.clone(),
                replacing: None,
            },
            ExportPresetChange::Save {
                name: "WEB".to_owned(),
                options: model.presets()[0].options.clone(),
                replacing: Some(first),
            },
        ]
    );
}

#[test]
fn a_name_or_options_that_cannot_be_saved_are_refused() {
    let mut model = model();
    for name in ["", "   ", "a\tb"] {
        model.form.name = name.to_owned();
        assert_eq!(model.save_preset(false), PresetStep::Refused, "{name:?}");
        assert!(!model.enabled(ExportControl::SavePreset));
    }
    model.form.name = "Web".to_owned();
    model.form.quality = "0".to_owned();
    assert_eq!(model.save_preset(false), PresetStep::Refused);
    assert!(model.presets().is_empty());
}

#[test]
fn no_more_presets_than_the_file_takes_are_saved() {
    let presets = (0..MAX_PRESETS).map(|at| preset(&format!("P{at}"), 90)).collect();
    let mut model = ExportDialogModel::new(&request(ExportOptions::default(), presets));
    model.form.name = "One more".to_owned();
    assert_eq!(model.save_preset(false), PresetStep::Full);
    model.form.name = "P0".to_owned();
    assert_eq!(model.save_preset(true), PresetStep::Saved);
    assert_eq!(model.presets().len(), MAX_PRESETS);
}

#[test]
fn deleting_removes_the_named_preset() {
    let mut model = ExportDialogModel::new(&request(ExportOptions::default(), vec![preset("Web", 80)]));
    assert_eq!(model.delete_target(), None);
    assert!(!model.delete_preset());
    model.form.name = "web".to_owned();
    assert_eq!(model.delete_target(), Some("Web"));
    assert!(model.enabled(ExportControl::DeletePreset));
    assert!(model.delete_preset());
    assert!(model.presets().is_empty());
    assert_eq!(model.form.name, "");
    let result = model.result(ExportDialogButton::Export).expect("valid");
    assert_eq!(
        result.preset_changes,
        vec![ExportPresetChange::Delete { name: "Web".to_owned() }]
    );
}

#[test]
fn the_three_buttons_give_their_results() {
    let mut model = model();
    assert_eq!(model.result(ExportDialogButton::Cancel), None);
    model.form.quality = "55".to_owned();
    let export = model.result(ExportDialogButton::Export).expect("valid");
    assert!(export.run);
    assert_eq!(export.options.quality, 55);
    let kept = model.result(ExportDialogButton::SaveSettings).expect("valid");
    assert!(!kept.run);
    assert_eq!(kept.options, export.options);
    assert_eq!(model.result(ExportDialogButton::Cancel), None);
    model.form.quality = "0".to_owned();
    assert_eq!(model.result(ExportDialogButton::Export), None);
    assert_eq!(model.result(ExportDialogButton::SaveSettings), None);
}

#[test]
fn the_texts_exist_in_both_languages() {
    assert_eq!(export_dialog_texts::scope_one("en", "a.jpg"), "1 photo: a.jpg");
    assert_eq!(export_dialog_texts::scope_many("vi-VN", 3), "3 ảnh");
    assert_eq!(
        export_dialog_texts::scope_versions("en", "a.jpg"),
        "All versions of a.jpg"
    );
    assert_eq!(
        export_dialog_texts::error("en", ExportDialogError::Size(MarkKind::Picture)),
        "Size: 1 to 100"
    );
    assert_eq!(
        export_dialog_texts::error("vi", ExportDialogError::Size(MarkKind::Text)),
        "Cỡ: 1 đến 20"
    );
}

#[test]
fn a_watermark_that_is_off_keeps_its_values_for_when_it_is_chosen_again() {
    let mark = text_mark();
    let mut request = request(ExportOptions::default(), Vec::new());
    request.mark = Some(Arc::new(mark.clone()));

    let mut model = ExportDialogModel::new(&request);

    assert_eq!(model.form.mark, MarkKind::None);
    assert_eq!(model.options(), Some(ExportOptions::default()));
    model.form.mark = MarkKind::Text;
    let chosen = model.options().and_then(|options| options.watermark);
    assert_eq!(chosen.as_deref(), Some(&mark));
}

fn offering(options: ExportOptions) -> ExportDialogModel {
    let mut request = request(options, Vec::new());
    request.upscale_offered = true;
    ExportDialogModel::new(&request)
}

#[test]
fn enlarging_and_a_longest_side_clear_each_other() {
    let mut model = offering(ExportOptions::default());
    model.form.side = SIDE_OTHER;
    model.form.side_other = "abc".to_owned();
    model.form.upscale = Some(Upscale::X2);
    model.upscale_chosen();
    assert_eq!(model.form.side, SIDE_ORIGINAL);
    assert_eq!(model.error(), None);
    assert_eq!(model.options().and_then(|o| o.upscale), Some(Upscale::X2));

    model.form.side = 1;
    model.side_chosen();
    assert_eq!(model.form.upscale, None);
    let chosen = model.options().expect("options");
    assert_eq!((chosen.longest_side, chosen.upscale), (Some(SIDE_CHOICES[0]), None));

    // "Original" in one list and "Off" in the other clear nothing.
    model.form.side = SIDE_ORIGINAL;
    model.form.upscale = Some(Upscale::X4);
    model.side_chosen();
    assert_eq!(model.form.upscale, Some(Upscale::X4));
    model.form.upscale = None;
    model.form.side = 2;
    model.upscale_chosen();
    assert_eq!(model.form.side, 2);
}

#[test]
fn the_enlargement_is_enabled_only_when_offered_and_for_8_bit_files() {
    let not_offered = model();
    assert!(!not_offered.enabled(ExportControl::Upscale));
    let mut model = offering(ExportOptions {
        upscale: Some(Upscale::X2),
        ..ExportOptions::default()
    });
    for format in ExportFormat::ALL {
        model.form.format = format;
        let takes = matches!(format, ExportFormat::Jpeg | ExportFormat::Png8 | ExportFormat::Tiff8);
        assert_eq!(model.enabled(ExportControl::Upscale), takes, "{format:?}");
        // The choice is kept for the formats that take it.
        assert_eq!(model.options().and_then(|o| o.upscale), Some(Upscale::X2));
    }
}

#[test]
fn the_name_pattern_and_folder_are_shown_trimmed_and_checked() {
    let target = ExportTarget {
        name_pattern: Some("{name}-web".to_owned()),
        folder: Some(r"D:\out".to_owned()),
    };
    let stored = ExportOptions {
        target: target.clone(),
        ..ExportOptions::default()
    };
    let mut model = ExportDialogModel::new(&request(stored.clone(), Vec::new()));
    assert_eq!(model.form.name_pattern, "{name}-web");
    assert_eq!(model.options(), Some(stored));

    model.form.name_pattern = "  ".to_owned();
    model.form.folder = String::new();
    assert_eq!(
        model.options().map(|options| options.target),
        Some(ExportTarget::default())
    );

    model.form.name_pattern = "a/b".to_owned();
    assert_eq!(model.error(), Some(ExportDialogError::NamePattern));
    assert!(!model.enabled(ExportControl::Export));

    model.form.name_pattern.clear();
    model.form.folder = "out".to_owned();
    assert_eq!(model.error(), Some(ExportDialogError::Folder));
    assert_eq!(model.options(), None);
}

#[test]
fn the_done_line_and_the_refusals_name_the_chosen_folder_in_both_languages() {
    for (code, done) in [
        ("en", "Exported a.jpg to the Export folder."),
        ("vi", "Đã xuất a.jpg vào thư mục Export."),
    ] {
        let moved = export_texts::done_in(code, done.to_owned(), r"D:\out");
        assert!(moved.contains(r"D:\out") && !moved.contains("Export."), "{moved}");
        assert!(export_texts::folder_unavailable(code, r"E:\gone").contains(r"E:\gone"));
        assert!(!export_texts::name_pattern_unusable(code).is_empty());
    }
}

#[test]
fn sharpening_and_keywords_are_shown_kept_and_saved_in_a_preset() {
    let stored = ExportOptions {
        sharpening: Sharpening::MattePaper,
        keywords_rating: true,
        ..ExportOptions::default()
    };
    let mut model = ExportDialogModel::new(&request(stored.clone(), Vec::new()));
    assert_eq!(model.form.sharpening, Sharpening::MattePaper);
    assert!(model.form.keywords_rating);
    assert_eq!(model.options(), Some(stored.clone()));

    for format in ExportFormat::ALL {
        model.form.format = format;
        let takes = format != ExportFormat::Dng;
        assert_eq!(model.enabled(ExportControl::Sharpening), takes, "{format:?}");
    }

    model.form.format = ExportFormat::Jpeg;
    model.form.name = "Print".to_owned();
    assert_eq!(model.save_preset(false), PresetStep::Saved);
    model.form.sharpening = Sharpening::None;
    model.form.keywords_rating = false;
    assert!(model.choose_preset(0));
    assert_eq!(model.options(), Some(stored));
}
